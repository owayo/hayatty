use std::{
    io,
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender, SyncSender},
    },
};

pub type Wake = Arc<dyn Fn() + Send + Sync>;
pub enum Input {
    Write(Vec<u8>),
    Resize(u16, u16),
}
pub enum Output {
    Data(Vec<u8>),
    End(String),
}

#[derive(Clone)]
pub struct Launch {
    pub name: String,
    pub explicit: bool,
    pub dir: PathBuf,
    command: PathBuf,
    #[cfg(windows)]
    batch: Option<PathBuf>,
}

impl Launch {
    #[cfg(windows)]
    pub fn is_batch(&self) -> bool {
        self.batch.is_some()
    }
    pub fn directory(path: PathBuf) -> io::Result<Self> {
        let dir = std::path::absolute(path)?;
        if !dir.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "指定したフォルダを開けません。",
            ));
        }
        Ok(Self {
            dir,
            explicit: true,
            ..Self::shell()
        })
    }
    pub fn shell() -> Self {
        #[cfg(windows)]
        let command = {
            let pwsh = PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_default())
                .join(r"PowerShell\7\pwsh.exe");
            if pwsh.is_file() {
                pwsh
            } else {
                PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default())
                    .join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
            }
        };
        #[cfg(target_os = "macos")]
        let command = std::env::var_os("SHELL")
            .map(PathBuf::from)
            .filter(|s| s.is_absolute() && s.is_file())
            .unwrap_or_else(|| "/bin/zsh".into());
        let mut dir = std::env::current_dir().unwrap_or_default();
        if let Some(home) = std::env::home_dir()
            && (dir.parent().is_none()
                || Some(dir.as_path())
                    == std::env::current_exe()
                        .ok()
                        .as_deref()
                        .and_then(|e| e.parent()))
        {
            dir = home;
        }
        #[cfg(windows)]
        let name = "PowerShell".to_owned();
        #[cfg(target_os = "macos")]
        let name = command
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        Self {
            name,
            explicit: false,
            command,
            dir,
            #[cfg(windows)]
            batch: None,
        }
    }

    #[cfg(windows)]
    pub fn batch(path: PathBuf) -> io::Result<Self> {
        if !path.is_file()
            || !path.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("bat") || ext.eq_ignore_ascii_case("cmd")
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Specify an existing .bat or .cmd file.",
            ));
        }
        let path = std::path::absolute(path)?;
        Ok(Self {
            name: path.file_name().unwrap().to_string_lossy().into_owned(),
            explicit: true,
            dir: path.parent().unwrap().into(),
            command: PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default())
                .join(r"System32\cmd.exe"),
            batch: Some(path),
        })
    }
}

#[derive(Clone)]
struct Sink {
    output: SyncSender<Output>,
    wake: Wake,
}
impl Sink {
    fn send(&self, event: Output) -> bool {
        if self.output.send(event).is_err() {
            return false;
        }
        (self.wake)();
        true
    }
}

pub struct Shell {
    pub input: Sender<Input>,
    pub output: Receiver<Output>,
}
impl Shell {
    pub fn open(launch: Launch, cols: u16, rows: u16, wake: Wake) -> Self {
        let (input, commands) = mpsc::channel();
        let (tx, output) = mpsc::sync_channel(32);
        let sink = Sink { output: tx, wake };
        std::thread::spawn(move || {
            if let Err(err) = run(launch, cols, rows, commands, sink.clone()) {
                sink.send(Output::End(err.to_string()));
            }
        });
        Self { input, output }
    }
}

#[cfg(windows)]
impl hayatty_pty::OutputSink for Sink {
    fn data(&mut self, _: i64, bytes: &[u8]) {
        self.send(Output::Data(bytes.to_vec()));
    }
    fn end(self: Box<Self>, _: i64) {}
}

#[cfg(windows)]
fn run(
    launch: Launch,
    cols: u16,
    rows: u16,
    commands: Receiver<Input>,
    sink: Sink,
) -> io::Result<()> {
    use hayatty_pty::{Backend, EnvPlan, Session, SessionOptions, command_line};
    use std::time::Duration;
    let mut env = EnvPlan::product();
    let exe = launch.command.to_string_lossy();
    let command = if let Some(batch) = &launch.batch {
        // cmd expands this variable once. Characters in the filename remain inside quotes.
        env.set.push((
            "HAYATTY_BATCH_PATH".into(),
            batch.to_string_lossy().into_owned(),
        ));
        format!(r#""{exe}" /d /v:off /s /c ""%HAYATTY_BATCH_PATH%"""#)
    } else {
        command_line(&[
            exe.as_ref(),
            "-NoLogo",
            "-NoExit",
            "-Command",
            include_str!("integration.ps1"),
        ])
    };
    let mut options = SessionOptions::new(&Backend::Inbox, &command, &env);
    options.cwd = Some(&launch.dir);
    options.cols = cols;
    options.rows = rows;
    let session = Session::start_with_sink(&options, Some(Box::new(sink.clone())))?;
    loop {
        match commands.recv_timeout(Duration::from_millis(250)) {
            Ok(Input::Write(bytes)) => session.write(&bytes)?,
            Ok(Input::Resize(w, h)) => session.resize(w, h)?,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(code) = session.child().wait(0)? {
                    // Closing ConPTY drains the reader before publishing the exit code.
                    let result = session.finish(Duration::from_secs(1))?;
                    sink.send(Output::End(
                        result.read_error.unwrap_or_else(|| format!("Exit {code}")),
                    ));
                    break;
                }
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn run(
    launch: Launch,
    cols: u16,
    rows: u16,
    commands: Receiver<Input>,
    sink: Sink,
) -> io::Result<()> {
    use std::{
        fs::File,
        io::{Read, Write},
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::process::CommandExt,
        },
        process::Command,
    };
    let size = |ws_col, ws_row| libc::winsize {
        ws_col,
        ws_row,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: openpty initializes two distinct descriptors on success. Both become owned Files.
    if unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size(cols, rows),
        )
    } == -1
    {
        return Err(io::Error::last_os_error());
    }
    let (mut master, slave) = unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
    for fd in [&master, &slave] {
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    let mut reader = master.try_clone()?;
    let mut cmd = Command::new(&launch.command);
    let _startup = if launch.command.file_name().is_some_and(|s| s == "zsh") {
        Some(ZshStartup::prepare(&mut cmd)?)
    } else {
        None
    };
    cmd.arg("-l")
        .current_dir(&launch.dir)
        .env("TERM", "xterm-256color")
        .env("TERM_PROGRAM", "hayatty")
        .env("COLORTERM", "truecolor")
        .stdin(slave.try_clone()?)
        .stdout(slave.try_clone()?)
        .stderr(slave);
    // SAFETY: fd 0 is the slave after the standard stream setup. No allocation in the child.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY.into(), 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    drop(cmd);
    let reader_thread = std::thread::spawn(move || {
        let mut buf = [0; 16384];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if !sink.send(Output::Data(buf[..n].to_vec())) {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        sink.send(Output::End("Exited".into()));
    });
    while let Ok(input) = commands.recv() {
        match input {
            Input::Write(bytes) => {
                if master.write_all(&bytes).is_err() {
                    break;
                }
            }
            Input::Resize(w, h) => unsafe {
                libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size(w, h));
            },
        }
        if reader_thread.is_finished() {
            break;
        }
    }
    drop(master);
    if child.try_wait()?.is_none() {
        let _ = child.kill();
    }
    let _ = child.wait();
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn powershell_accepts_predictions_by_step_or_in_full() {
        use hayatty_pty::{Backend, EnvPlan, Session, SessionOptions, command_line};
        let exe = Launch::shell().command;
        let script = concat!(
            r#"
            Import-Module PSReadLine
            if (![Microsoft.PowerShell.PSConsoleReadLine].GetMethod('AcceptSuggestion')) {
                [Console]::WriteLine('NO_PREDICTIONS')
                exit
            }
            Set-PSReadLineOption -HistorySaveStyle SaveNothing -PredictionSource History
            Set-PSReadLineKeyHandler -Chord Ctrl+p -ScriptBlock {
                [Microsoft.PowerShell.PSConsoleReadLine]::RevertLine()
                [Microsoft.PowerShell.PSConsoleReadLine]::ClearHistory()
                [Microsoft.PowerShell.PSConsoleReadLine]::AddToHistory('echo hayatty42 C:\my\src\file "two words" end')
                [Console]::WriteLine("READY[$((Get-PSReadLineOption).PredictionSource)]")
            }
            function prompt { 'test> ' }
            Set-PSReadLineKeyHandler -Chord Ctrl+g -ScriptBlock {
                $line = $null
                $pos = 0
                [Microsoft.PowerShell.PSConsoleReadLine]::GetBufferState([ref]$line,[ref]$pos)
                [Console]::WriteLine("BUF[$line]@$pos!")
            }
            "#,
            include_str!("integration.ps1")
        );
        let command = command_line(&[
            &exe.to_string_lossy(),
            "-NoProfile",
            "-NoLogo",
            "-NoExit",
            "-Command",
            script,
        ]);
        let env = EnvPlan::product();
        let mut options = SessionOptions::new(&Backend::Inbox, &command, &env);
        options.cols = 140;
        let (tx, rx) = mpsc::sync_channel(32);
        let sink = Sink {
            output: tx,
            wake: Arc::new(|| {}),
        };
        let session = Session::start_with_sink(&options, Some(Box::new(sink))).unwrap();
        let wait_for = |needle: &str| {
            let mut raw = Vec::new();
            while let Ok(Output::Data(bytes)) = rx.recv_timeout(Duration::from_secs(5)) {
                raw.extend(bytes);
                let text = String::from_utf8_lossy(&raw);
                if text.contains("NO_PREDICTIONS") {
                    return false;
                }
                if text.contains(needle) {
                    return true;
                }
            }
            panic!("missing {needle:?} in {:?}", String::from_utf8_lossy(&raw))
        };
        if !wait_for("133;B") {
            return;
        }
        let reset = || {
            session.write(b"\x10").unwrap();
            assert!(wait_for("READY[History]"));
        };
        let check = |key: &[u8], line: &str, cursor: usize| {
            session.write(key).unwrap();
            session.write(b"\x07").unwrap();
            assert!(wait_for(&format!("BUF[{line}]@{cursor}!")));
        };
        reset();
        session.write(b"echo haya").unwrap();
        assert!(wait_for("two words"));
        check(b"\x1b[C", "echo hayatty42", 14);
        check(b"\x1b[C", r"echo hayatty42 C:\", 18);
        check(b"\x1b[C", r"echo hayatty42 C:\my\", 21);
        check(b"\x1b[C", r"echo hayatty42 C:\my\src\", 25);
        check(b"\x1b[C", r"echo hayatty42 C:\my\src\file", 29);
        check(
            b"\x1b[C",
            r#"echo hayatty42 C:\my\src\file "two words""#,
            41,
        );
        let full = r#"echo hayatty42 C:\my\src\file "two words" end"#;
        check(b"\t", full, full.len());
        check(b"\x1b[D\x1b[D\x1b[C", full, full.len() - 1);
        check(b"\x1b[C", full, full.len());
        check(b"\x1b[C", full, full.len());
        reset();
        session.write(b"echo haya").unwrap();
        assert!(wait_for("two words"));
        check(b"\t", full, full.len());
        reset();
        check(b"Get-ChildIte\t", "Get-ChildItem", 13);
    }

    #[test]
    fn interactive_shell_marks_commands() {
        let shell = Shell::open(Launch::shell(), 100, 26, Arc::new(|| {}));
        let mut raw = Vec::new();
        let mut sent = false;
        while let Ok(Output::Data(bytes)) = shell.output.recv_timeout(Duration::from_secs(8)) {
            raw.extend(bytes);
            let text = String::from_utf8_lossy(&raw);
            if !sent && (text.contains("133;B") || text.contains("> ")) {
                shell
                    .input
                    .send(Input::Write(b"echo hello123\r".to_vec()))
                    .unwrap();
                sent = true;
            }
            if sent && text.matches("133;B").count() > 1 {
                break;
            }
        }
        let out = String::from_utf8_lossy(&raw);
        assert!(
            out.contains("133;C") && out.contains("hello123") && out.contains("133;A;cwd="),
            "{out:?}"
        );
        let mut term = hayatty_vt::Terminal::new(100, 26, Default::default());
        term.feed(&raw);
        let block = term.commands().back().unwrap().clone();
        assert_eq!(
            term.extract_text(block.input, block.output).trim_end(),
            "echo hello123"
        );
        assert_eq!(
            term.extract_text(block.output, block.end.unwrap())
                .trim_end(),
            "hello123"
        );
    }

    #[test]
    fn explorer_starts_powershell_in_the_selected_directory() {
        let dir = std::env::temp_dir().join(format!(
            "Hayatty folder 日本語 & 100% {}",
            std::process::id()
        ));
        std::fs::create_dir(&dir).unwrap();
        let launch = Launch::directory(dir.join(".")).unwrap();
        assert_eq!(launch.dir, dir);
        assert!(launch.batch.is_none());
        assert!(Launch::directory(dir.join("missing")).is_err());
        let shell = Shell::open(launch, 120, 26, Arc::new(|| {}));
        let mut term = hayatty_vt::Terminal::new(120, 26, Default::default());
        while let Ok(Output::Data(bytes)) = shell.output.recv_timeout(Duration::from_secs(10)) {
            term.feed(&bytes);
            if term.shell_directory().1 != 0 {
                break;
            }
        }
        let reported = PathBuf::from(term.shell_directory().0);
        drop(shell);
        assert_eq!(
            std::fs::canonicalize(reported).unwrap(),
            std::fs::canonicalize(&dir).unwrap()
        );
        // The process may still have the directory open until ConPTY drains.
        for _ in 0..100 {
            if std::fs::remove_dir(&dir).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn batch_runs_from_its_directory_and_reports_exit_code() {
        let dir =
            std::env::temp_dir().join(format!("Hayatty 日本語 & 100% {}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let script = dir.join("確認 & 100%.cmd");
        std::fs::write(
            &script,
            "@echo off\r\nchcp 65001 >nul\r\nif exist marker.txt echo batch-ok 日本語の確認\r\nexit /b 7\r\n",
        )
        .unwrap();
        let marker = dir.join("marker.txt");
        std::fs::write(&marker, "").unwrap();
        assert!(Launch::batch(marker.clone()).is_err());
        let shell = Shell::open(
            Launch::batch(script.clone()).unwrap(),
            80,
            25,
            Arc::new(|| {}),
        );
        let mut raw = Vec::new();
        let result = loop {
            match shell.output.recv_timeout(Duration::from_secs(10)).unwrap() {
                Output::Data(bytes) => raw.extend(bytes),
                Output::End(status) => break status,
            }
        };
        drop(shell);
        std::fs::remove_file(marker).unwrap();
        std::fs::remove_file(script).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert_eq!(result, "Exit 7");
        assert!(String::from_utf8_lossy(&raw).contains("batch-ok 日本語の確認"));
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn zsh_steps_keep_quoted_paths_and_escaped_spaces_together() {
    let check = concat!(
        include_str!("integration.zsh"),
        r#"
        [[ $(bindkey '^I') == *' _hayatty_accept' &&
           $(bindkey '^[[C') == *' _hayatty_accept' &&
           $(bindkey '^[OC') == *' _hayatty_accept' ]] || exit 1
        line='echo h'
        for part in 'ello' ' /usr/' 'local/' 'bin' ' "my dir/' 'a b"' ' one\ two' ' end'; do
            _hayatty_step 'echo hello /usr/local/bin "my dir/a b" one\ two end' "${#line}"
            [[ $REPLY == "$part" ]] || { print -r -- "got $REPLY, expected $part"; exit 1; }
            line+=$part
        done
        "#
    );
    let output = std::process::Command::new("/bin/zsh")
        .args(["-fc", check])
        .env("HAYATTY_ZDOTDIR", "/dev/null")
        .output()
        .unwrap();
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{output:?}"
    );
}

#[cfg(target_os = "macos")]
struct ZshStartup(PathBuf);
#[cfg(target_os = "macos")]
impl ZshStartup {
    fn prepare(cmd: &mut std::process::Command) -> io::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        static ID: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hayatty-{}-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let startup = Self(dir);
        for name in [".zshenv", ".zprofile"] {
            std::fs::write(
                startup.0.join(name),
                format!(
                    r#"if [[ -r "${{HAYATTY_ZDOTDIR:-$HOME}}/{name}" ]]; then source "${{HAYATTY_ZDOTDIR:-$HOME}}/{name}"; fi
"#
                ),
            )?;
        }
        std::fs::write(startup.0.join(".zshrc"), include_str!("integration.zsh"))?;
        cmd.env(
            "HAYATTY_ZDOTDIR",
            std::env::var_os("ZDOTDIR").unwrap_or_default(),
        )
        .env("ZDOTDIR", &startup.0);
        Ok(startup)
    }
}
#[cfg(target_os = "macos")]
impl Drop for ZshStartup {
    fn drop(&mut self) {
        for name in [".zshenv", ".zprofile", ".zshrc"] {
            let _ = std::fs::remove_file(self.0.join(name));
        }
        let _ = std::fs::remove_dir(&self.0);
    }
}
