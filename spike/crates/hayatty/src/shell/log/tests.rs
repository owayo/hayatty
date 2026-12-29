use super::*;
use crate::{
    app::App,
    shell::{Input, Launch, PtyBytes},
};
use std::{
    fs, thread,
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(8);

fn script(line: &str) -> Launch {
    #[cfg(windows)]
    let (program, args) = ("cmd.exe", vec!["/d".into(), "/c".into(), line.into()]);
    #[cfg(target_os = "macos")]
    let (program, args) = ("/bin/sh", vec!["-c".into(), line.into()]);
    Launch::log(program.into(), args).unwrap()
}

fn collect(shell: &Shell) -> (Vec<u8>, String) {
    let mut data = Vec::new();
    loop {
        match shell.recv_output(TIMEOUT).unwrap() {
            Output::Data(bytes) => data.extend_from_slice(bytes.as_slice()),
            Output::End(status) => return (data, status),
            Output::Directory(_) => panic!("unexpected directory in log"),
            #[cfg(windows)]
            Output::ReviewPaste(_) => panic!("unexpected paste in read-only log"),
        }
    }
}

#[cfg(windows)]
#[test]
fn log_output_never_supplies_a_launch_directory() {
    use crate::app::tests::{app, connect_output};

    let mut a = app();
    let tx = connect_output(a.tab_mut());
    a.tab_mut().shell.as_mut().unwrap().input =
        Destination::Log(Control(Arc::new(Mutex::new(State::Starting))));
    let folder = a.tab().display_folder().to_owned();
    tx.send(Output::from_bytes(b"\x1b]9;9;C:\\demo\\log\x07"))
        .unwrap();
    a.sync_output();
    assert_eq!(a.tab().display_folder(), folder);
    assert!(a.tab().shell_launch().reported_dir.is_none());
}

#[test]
fn log_program_reports_stay_hidden_after_exit() {
    use crate::app::tests::{app, connect_output};

    for state in ["blocked", "working", "done", "error", "idle"] {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        a.tab_mut().shell.as_mut().unwrap().input =
            Destination::Log(Control(Arc::new(Mutex::new(State::Starting))));

        let report = format!("\x1b]7501;state={state}\x07");
        tx.send(Output::from_bytes(report.as_bytes())).unwrap();
        a.sync_output();
        assert!(a.tab().term.program_status().is_some(), "{state}");
        assert_eq!(a.tab().program(), None);
        assert_eq!(a.workspace().program_state(), None);

        tx.send(Output::End("Exit 0".into())).unwrap();
        a.sync_output();
        assert_eq!(a.tab().status.as_deref(), Some("Exit 0"));
        assert_eq!(a.tab().program(), None, "{state}");
        assert_eq!(a.workspace().program_state(), None);
        assert_eq!(a.tab().term.program_status(), None);
    }
}

#[test]
fn interactive_shell_keeps_completed_program_reports_after_exit() {
    use crate::app::tests::{app, connect_output};
    use hayatty_vt::ProgramState::{Done, Error};

    for (state, expected) in [("done", Done), ("error", Error)] {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        let report = format!("\x1b]7501;state={state}\x07");
        tx.send(Output::from_bytes(report.as_bytes())).unwrap();
        a.sync_output();
        tx.send(Output::End("Exit 0".into())).unwrap();
        a.sync_output();
        assert_eq!(a.tab().program().unwrap().state, expected);
        assert_eq!(a.workspace().program_state(), Some(expected));
    }
}

#[test]
fn drains_both_streams_in_pipe_order_through_the_unterminated_tail() {
    let dir = std::env::temp_dir().join(format!("hayatty log 日本語 {}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    #[cfg(windows)]
    let mut launch = script("type first & type second 1>&2 & type last & exit /b 7");
    #[cfg(target_os = "macos")]
    let mut launch = script("cat first; cat second >&2; cat last; exit 7");
    launch.dir = dir.clone();
    let first = "abcdefghijklmno\n".repeat(140_000);
    let second = "\x1b[32m日本語\x1b[0m\r\n".repeat(140_000);
    let last = "末尾";
    fs::write(dir.join("first"), &first).unwrap();
    fs::write(dir.join("second"), &second).unwrap();
    fs::write(dir.join("last"), last).unwrap();
    let shell = Shell::open(launch.clone(), 80, 24, Arc::new(|| {}));
    let (bytes, status) = collect(&shell);
    assert_eq!(status, "Exit 7");
    assert!(bytes == format!("{first}{second}{last}").as_bytes());
    drop(shell);

    fs::write(dir.join("first"), "start\n").unwrap();
    fs::write(dir.join("second"), "\x1b[32m日本語\x1b[0m\r\n").unwrap();
    let mut app = App::new(
        800,
        600,
        Arc::new(|| {}),
        launch,
        crate::preferences::StartupConfig::load(),
    );
    assert!(app.transient);
    let start = Instant::now();
    while app.tab().status.is_none() {
        assert!(start.elapsed() < TIMEOUT);
        app.sync_output();
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(app.tab().status.as_deref(), Some("Exit 7"));
    let term = &app.tab().term;
    assert_eq!(term.row_text(0).trim_end(), "start");
    assert_eq!(term.row_text(1).trim_end(), "日本語");
    assert_eq!(term.row_text(2).trim_end(), last);
    assert!((3..term.rows()).all(|row| term.row_text(row).is_empty()));
    assert_eq!(
        term.style_of(term.row_cells(1)[0]).fg,
        hayatty_vt::Color::indexed(2)
    );
    assert!(!app.tab().shell_launch().is_log());
    drop(app);
    for file in ["first", "second", "last"] {
        fs::remove_file(dir.join(file)).unwrap();
    }
    remove_log_dir(&dir).unwrap();
}

fn remove_log_dir(dir: &std::path::Path) -> io::Result<()> {
    // A background process can briefly retain the working directory after
    // the log has ended. Retry only that sharing violation, never the test.
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
        let start = Instant::now();
        loop {
            match fs::remove_dir(dir) {
                Err(e)
                    if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32)
                        && start.elapsed() < TIMEOUT =>
                {
                    thread::sleep(Duration::from_millis(10));
                }
                result => return result,
            }
        }
    }
    #[cfg(not(windows))]
    fs::remove_dir(dir)
}

#[cfg(windows)]
const BACKGROUND_ARGS: [&str; 3] = [
    "--ignored",
    "--exact",
    "shell::log::tests::background_writer",
];

#[cfg(windows)]
#[test]
#[ignore = "subprocess fixture for completed_log_keeps_background_processes"]
fn background_writer() {
    use std::{
        os::windows::{io::AsRawHandle, process::CommandExt},
        path::Path,
    };
    use windows_sys::Win32::{
        Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation},
        System::Threading::CREATE_NO_WINDOW,
    };

    const CHILD: &str = "HAYATTY_TEST_LOG_BACKGROUND";
    if std::env::var_os(CHILD).is_some() {
        let start = Instant::now();
        while !Path::new("release").exists() {
            assert!(start.elapsed() < TIMEOUT);
            thread::sleep(Duration::from_millis(10));
        }
        fs::write("done", []).unwrap();
        return;
    }
    // Redirecting both streams alone still passes inheritable pipe handles to the child.
    for handle in [io::stdout().as_raw_handle(), io::stderr().as_raw_handle()] {
        // SAFETY: The log reader gave this subprocess both writable pipe handles.
        assert_ne!(
            unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) },
            0
        );
    }
    drop(
        Command::new(std::env::current_exe().unwrap())
            .args(BACKGROUND_ARGS)
            .env(CHILD, "1")
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    if Path::new("nonzero").exists() {
        std::process::exit(7);
    }
}

#[cfg(windows)]
#[test]
fn completed_log_keeps_background_processes() {
    for code in [0, 7] {
        let dir = std::env::temp_dir().join(format!("hayatty-log-{}-{code}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        if code != 0 {
            fs::write(dir.join("nonzero"), []).unwrap();
        }
        let mut launch = Launch::log(
            std::env::current_exe().unwrap(),
            BACKGROUND_ARGS.into_iter().map(Into::into).collect(),
        )
        .unwrap();
        launch.dir = dir.clone();
        let shell = Shell::open(launch, 80, 24, Arc::new(|| {}));
        assert_eq!(collect(&shell).1, format!("Exit {code}"));
        drop(shell);

        // The grandchild must still run after the job handle and tab have closed.
        fs::write(dir.join("release"), []).unwrap();
        let start = Instant::now();
        while !dir.join("done").exists() && start.elapsed() < TIMEOUT {
            thread::sleep(Duration::from_millis(10));
        }
        let completed = dir.join("done").exists();
        for file in ["nonzero", "release", "done"] {
            if dir.join(file).exists() {
                fs::remove_file(dir.join(file)).unwrap();
            }
        }
        remove_log_dir(&dir).unwrap();
        assert!(completed, "background process stopped after Exit {code}");
    }
}

// Use the test binary twice so READY comes from the grandchild after it
// inherits the pipe. Starting PowerShell can itself exceed TIMEOUT on CI.
#[cfg(windows)]
const WRITER_ARGS: [&str; 4] = [
    "--ignored",
    "--exact",
    "--nocapture",
    "shell::log::tests::inherited_writer",
];

#[cfg(windows)]
#[test]
#[ignore = "subprocess fixture for interrupt_and_close_release_inherited_writers"]
fn inherited_writer() {
    const CHILD: &str = "HAYATTY_TEST_LOG_WRITER";
    if std::env::var_os(CHILD).is_some() {
        println!("READY");
        thread::sleep(Duration::from_secs(30));
        return;
    }
    let status = Command::new(std::env::current_exe().unwrap())
        .args(WRITER_ARGS)
        .env(CHILD, "1")
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn interrupt_and_close_release_inherited_writers() {
    #[cfg(windows)]
    let launch = Launch::log(
        std::env::current_exe().unwrap(),
        WRITER_ARGS.into_iter().map(Into::into).collect(),
    )
    .unwrap();
    #[cfg(target_os = "macos")]
    let launch = script("sleep 30 & echo READY; wait");
    for close in [false, true] {
        let shell = Shell::open(launch.clone(), 80, 24, Arc::new(|| {}));
        let mut output = Vec::new();
        while !output.windows(5).any(|w| w == b"READY") {
            let Output::Data(bytes) = shell.recv_output(TIMEOUT).unwrap() else {
                panic!("child did not start: {output:?}");
            };
            output.extend_from_slice(bytes.as_slice());
        }
        let Destination::Log(control) = &shell.input else {
            panic!()
        };
        let control = control.clone();
        assert!(shell.send(Input::Write(PtyBytes::copy(b"x"))).is_err());
        assert!(shell.send(Input::Resize(40, 12)).is_err());
        if close {
            drop(shell);
        } else {
            use crate::app::{KeyModifiers, TerminalKey, tests::app};
            let mut a = app();
            a.tab_mut().shell = Some(shell);
            a.tab_mut().term.feed(b"\x1b[>1u");
            a.paste("ignored");
            a.send_key(
                TerminalKey::Character('c'),
                KeyModifiers {
                    ctrl: true,
                    ..Default::default()
                },
            );
            assert_eq!(collect(a.tab().shell.as_ref().unwrap()).1, "Cancelled");
        }
        let start = Instant::now();
        while !matches!(*control.0.lock().unwrap(), State::Finished) {
            assert!(start.elapsed() < TIMEOUT);
            thread::sleep(Duration::from_millis(5));
        }
    }
}

#[test]
fn dropping_a_full_queue_unblocks_the_reader() {
    #[cfg(windows)]
    let launch = script("for /l %i in (1,1,1000000) do @echo %i");
    #[cfg(target_os = "macos")]
    let launch = script("exec /usr/bin/yes");
    let (tx, rx) = mpsc::channel();
    let shell = Shell::open(
        launch,
        80,
        24,
        Arc::new(move || {
            let _ = tx.send(());
        }),
    );
    // The extra wake precedes the blocking send on a full queue.
    for _ in 0..=super::SLOTS {
        rx.recv_timeout(TIMEOUT).unwrap();
    }
    let Destination::Log(control) = &shell.input else {
        panic!()
    };
    let control = control.clone();
    drop(shell);
    assert!(matches!(
        rx.recv_timeout(TIMEOUT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
    assert!(matches!(*control.0.lock().unwrap(), State::Finished));
}

#[test]
fn invalid_program_ends_the_log_without_opening_an_interactive_shell() {
    assert!(Launch::log("".into(), vec![]).is_err());
    #[cfg(windows)]
    assert!(Launch::log("task.CMD".into(), vec![]).is_err());
    let missing = std::env::current_exe().unwrap().join("missing");
    let launch = Launch::log(missing, vec![]).unwrap();
    let shell = Shell::open(launch, 80, 24, Arc::new(|| {}));
    let (bytes, status) = collect(&shell);
    assert!(bytes.is_empty());
    assert!(!status.is_empty() && !status.starts_with("Exit"));
}

#[test]
fn log_suppresses_kitty_notifications_and_discards_an_unfinished_one_on_exit() {
    use crate::app::tests::{app, connect_output};

    let mut a = app();
    let tab = &mut a.spaces[0].tabs[0];
    let tx = connect_output(tab);
    tab.shell.as_mut().unwrap().input =
        Destination::Log(Control(Arc::new(Mutex::new(State::Starting))));
    tx.send(Output::from_bytes(b"\x1b]99;;hidden\x07")).unwrap();
    a.sync_output();
    assert!(a.notices.latest().is_none());

    tx.send(Output::from_bytes(b"\x1b]99;i=job:d=0;old\x07"))
        .unwrap();
    a.sync_output();
    tx.send(Output::End("Exit 0".into())).unwrap();
    a.sync_output();
    assert!(a.notices.latest().is_none());
    let tab = &mut a.spaces[0].tabs[0];
    assert!(tab.shell.is_none());
    tab.term.feed(b"\x1b]99;i=job:p=body;new\x07");
    assert!(tab.term.take_notification().unwrap().title.is_empty());
}
