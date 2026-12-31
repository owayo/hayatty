use super::*;
use crate::{
    app::App,
    shell::{Input, Launch, PtyBytes},
};
#[cfg(windows)]
use std::process::Stdio;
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
    // the log has ended.
    #[cfg(windows)]
    return remove_unused(|| fs::remove_dir(dir));
    #[cfg(not(windows))]
    fs::remove_dir(dir)
}

/// Retry only a sharing violation, never the test.
#[cfg(windows)]
fn remove_unused(remove: impl Fn() -> io::Result<()>) -> io::Result<()> {
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;
    let start = Instant::now();
    loop {
        match remove() {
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

#[cfg(windows)]
thread_local! {
    /// Runs once, as soon as the next command of this thread exists.
    pub(super) static SPAWNED: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
}

#[cfg(windows)]
const EXIT_ARGS: [&str; 3] = [
    "--ignored",
    "--exact",
    "shell::log::tests::exits_while_starting_a_command",
];
#[cfg(windows)]
const EXIT_ROLE: &str = "HAYATTY_TEST_LOG_EXIT";

#[cfg(windows)]
#[test]
#[ignore = "subprocess fixture for a_process_that_ends_while_starting_a_command_leaves_nothing"]
fn exits_while_starting_a_command() {
    let Ok(role) = std::env::var(EXIT_ROLE) else {
        return;
    };
    if role == "command" {
        thread::sleep(Duration::from_secs(30));
        return;
    }
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(EXIT_ARGS).env(EXIT_ROLE, "command");
    let run = |command| {
        Control::new().capture(command, |mut out| io::copy(&mut out, &mut io::sink()).ok())
    };
    if role == "created" {
        SPAWNED.set(Some(Box::new(|| std::process::exit(9))));
        run(command);
        unreachable!("the command did not start");
    }
    let delay = Duration::from_micros(role.parse().unwrap());
    let (ready, started) = mpsc::channel();
    thread::spawn(move || {
        ready.send(()).unwrap();
        run(command);
    });
    started.recv().unwrap();
    let start = Instant::now();
    while start.elapsed() < delay {
        std::hint::spin_loop();
    }
    std::process::exit(9);
}

#[cfg(windows)]
#[test]
fn a_process_that_ends_while_starting_a_command_leaves_nothing() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

    let dir = std::env::temp_dir().join(format!("hayatty-log-exit-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let log = dir.join("output.log");
    let exe = std::env::current_exe().unwrap();
    // End right after the command exists, then at several points of its start.
    let delays = (0..24).map(|i| (i * 250).to_string());
    for role in std::iter::once("created".to_owned()).chain(delays) {
        // Like a redirection in PowerShell, this does not let anyone delete a file in use.
        let output = fs::File::options()
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&log)
            .unwrap();
        let mut parent = Command::new(&exe)
            .args(EXIT_ARGS)
            .env(EXIT_ROLE, &role)
            .stdin(Stdio::null())
            .stdout(output)
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        assert_eq!(parent.wait().unwrap().code(), Some(9), "{role}");
        // `parent` keeps its process ID from being used again.
        let start = Instant::now();
        loop {
            let mut left = hayatty_pty::child_processes(parent.id()).unwrap();
            left.retain(|child| exe.file_name().is_some_and(|name| *name == *child.exe));
            if left.is_empty() {
                break;
            }
            assert!(start.elapsed() < TIMEOUT, "after {role}: {left:?}");
            thread::sleep(Duration::from_millis(5));
        }
        remove_unused(|| fs::remove_file(&log)).unwrap();
    }
    fs::remove_dir(&dir).unwrap();
}

#[cfg(windows)]
const REPORT_ARGS: [&str; 4] = [
    "--ignored",
    "--exact",
    "--nocapture",
    "shell::log::tests::reports_how_it_started",
];
#[cfg(windows)]
const REPORT_HANDLE: &str = "HAYATTY_TEST_LOG_HANDLE";
#[cfg(windows)]
const REPORT_BYTES: usize = 54_321;

#[cfg(windows)]
#[test]
#[ignore = "subprocess fixture for commands_start_like_those_of_the_standard_library"]
fn reports_how_it_started() {
    use std::{mem::ManuallyDrop, os::windows::io::FromRawHandle};

    let Ok(handle) = std::env::var(REPORT_HANDLE) else {
        return;
    };
    println!("arguments {:?}", std::env::args_os().collect::<Vec<_>>());
    println!("variables {:?}", std::env::vars_os().collect::<Vec<_>>());
    println!("directory {:?}", std::env::current_dir().unwrap());
    println!("input {:?}", io::read_to_string(io::stdin()).unwrap());
    eprintln!("error output");
    let handle = handle.parse::<usize>().unwrap() as *mut std::ffi::c_void;
    // SAFETY: only the size is read, and the handle is never closed. Without a file behind the
    // number, the call fails.
    let file = ManuallyDrop::new(unsafe { fs::File::from_raw_handle(handle) });
    let inherited = file
        .metadata()
        .is_ok_and(|m| m.len() == REPORT_BYTES as u64);
    println!("inherited {inherited}");
    std::process::exit(-7);
}

#[cfg(windows)]
#[test]
fn commands_start_like_those_of_the_standard_library() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};

    let dir = std::env::temp_dir().join(format!("hayatty 起動 {}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    // A file that this process passes on, like an output that its own parent redirected.
    fs::write(dir.join("open"), [0; REPORT_BYTES]).unwrap();
    let open = fs::File::open(dir.join("open")).unwrap();
    // SAFETY: the file stays open until the end of the test.
    let marked = unsafe {
        SetHandleInformation(
            open.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    };
    assert_ne!(marked, 0);

    // The extension is added to a path as well as to a name.
    let exe = std::env::current_exe().unwrap().with_extension("");
    let command = || {
        let mut command = Command::new(&exe);
        command
            .args(REPORT_ARGS)
            .args([
                "two words",
                "",
                r#"say "hi""#,
                r#"no"space"#,
                r"C:\dir\",
                r"C:\a b\",
            ])
            .args([r#"C:\a b\" c"#, "tab\there", "line\nbreak", "日本語 の 値"])
            .env(REPORT_HANDLE, (open.as_raw_handle() as usize).to_string())
            .env("HAYATTY_test_値", "a=b 値")
            .env_remove("temp")
            .current_dir(&dir);
        command
    };
    let start = |command, errors: Option<PipeWriter>| {
        let control = Control::new();
        let (mut reader, writer) = io::pipe().unwrap();
        let (mut child, group) = platform::spawn(command, writer, errors).unwrap();
        control.attach(group);
        let mut output = String::new();
        reader.read_to_string(&mut output).unwrap();
        (output, platform::wait(&mut child, &control).unwrap().0)
    };
    let expected = command().stdin(Stdio::null()).output().unwrap();
    let text = String::from_utf8(expected.stdout).unwrap();
    // The standard library passes on every handle, which kept logs open.
    assert!(text.contains("inherited true"), "{text}");
    let text = text.replace("inherited true", "inherited false");
    let (output, status) = start(command(), None);
    assert_eq!(output, text);
    assert_eq!(status, expected.status);
    assert_eq!(status.code(), Some(-7));

    let (mut reader, writer) = io::pipe().unwrap();
    assert_eq!(start(command(), Some(writer)).0, text);
    let mut errors = String::new();
    reader.read_to_string(&mut errors).unwrap();
    assert_eq!(errors.trim_end(), "error output");

    // A name is looked up outside of the current directory, and has to be a program.
    let mut shell = Command::new("cmd");
    shell.args(["/d", "/c", "echo two  words"]);
    assert_eq!(start(shell, None).0, "two  words\r\n");
    for (name, kind) in [
        ("hayatty-test-missing", io::ErrorKind::NotFound),
        ("", io::ErrorKind::InvalidInput),
        ("a\0b", io::ErrorKind::InvalidInput),
    ] {
        let (_reader, writer) = io::pipe().unwrap();
        let error = platform::spawn(Command::new(name), writer, None)
            .err()
            .unwrap();
        assert_eq!(error.kind(), kind, "{name:?}");
    }
    let batch = dir.join("script.cmd");
    fs::write(&batch, "@exit /b 0\r\n").unwrap();
    for name in [batch.clone(), dir.join("script.cmd. ")] {
        let (_reader, writer) = io::pipe().unwrap();
        assert!(platform::spawn(Command::new(name), writer, None).is_err());
    }
    drop(open);
    for file in [dir.join("open"), batch] {
        remove_unused(|| fs::remove_file(&file)).unwrap();
    }
    remove_log_dir(&dir).unwrap();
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
