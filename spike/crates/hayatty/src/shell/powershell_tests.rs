//! `integration.ps1` in an interactive Windows PowerShell and PowerShell 7. What the user has set up
//! runs before it, where `$PROFILE` would, and PSReadLine never saves its history.
use super::*;
use crate::blocks::{Part, extract};
use hayatty_pty::command_line;
use hayatty_vt::Terminal;
use std::time::{Duration, Instant};

const INTEGRATION: &str = include_str!("../integration.ps1");
const PROMPT: &str = "function global:prompt { 'mine> ' }\n";
const LIMIT: Duration = Duration::from_secs(40);

struct Session {
    shell: Shell,
    term: Terminal,
    /// What arrived since the last keys.
    raw: Vec<u8>,
    name: String,
}

/// Windows PowerShell, and PowerShell 7 if it is installed.
fn shells() -> Vec<PathBuf> {
    let root = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    let mut all = vec![root.join(r"System32\WindowsPowerShell\v1.0\powershell.exe")];
    all.push(Launch::shell().command);
    all.dedup();
    all
}

impl Session {
    fn start(exe: &std::path::Path, profile: &str, integration: &str) -> Self {
        let script = format!(
            "Import-Module PSReadLine\nSet-PSReadLineOption -HistorySaveStyle SaveNothing\n\
             {profile}\n$global:HayattyKittyGraphics = $false\n{integration}"
        );
        let exe = exe.to_str().unwrap();
        let command = command_line(&[exe, "-NoProfile", "-NoLogo", "-NoExit", "-Command", &script]);
        let backend = conpty_tests::backends().pop().unwrap();
        Self {
            shell: Shell::command(&backend, command, &[], 120, Arc::new(|| {})),
            term: Terminal::new(120, 40, Default::default()),
            raw: Vec::new(),
            name: exe.rsplit('\\').next().unwrap().to_owned(),
        }
    }

    fn receive(&mut self, limit: Duration) -> bool {
        let Ok(Output::Data(bytes)) = self.shell.recv_output(limit) else {
            return false;
        };
        let shell = &self.shell;
        self.raw.extend_from_slice(bytes.as_slice());
        self.term
            .feed_with_reply_bytes(bytes.as_slice(), |reply| shell.send_reply(reply));
        true
    }

    /// Wait until `done` holds for what arrived since the last keys, and for the rest of it.
    fn wait(&mut self, what: &str, done: impl Fn(&str, &Terminal) -> bool) {
        let end = Instant::now() + LIMIT;
        while !done(&String::from_utf8_lossy(&self.raw), &self.term) {
            assert!(
                Instant::now() < end && self.receive(LIMIT),
                "{}: no {what} in {:?}, screen {:?}",
                self.name,
                String::from_utf8_lossy(&self.raw),
                self.rows()
            );
        }
        while self.receive(Duration::from_millis(150)) {}
    }

    fn keys(&mut self, keys: &str) {
        self.raw.clear();
        let keys = PtyBytes::Owned(keys.as_bytes().to_vec());
        self.shell.send(Input::Write(keys)).unwrap();
    }

    /// Type a line, and wait for the marks of the prompt after it.
    fn run(&mut self, line: &str) {
        self.keys(&format!("{line}\r"));
        self.wait("prompt", |raw, _| {
            let ran = raw.find("133;C");
            ran.is_some_and(|start| raw[start..].contains("133;B"))
        });
    }

    fn rows(&self) -> Vec<String> {
        let rows = (0..self.term.rows()).map(|row| self.term.row_text(row));
        rows.map(|row| row.trim_end().to_owned())
            .filter(|row| !row.is_empty())
            .collect()
    }

    /// Prompt, command, output and exit code of the last command.
    fn last(&mut self) -> (String, String, String, Option<i32>) {
        let block = self.term.commands().back().unwrap().clone();
        let mut read = |part| extract(&mut self.term, &block, part).trim_end().to_owned();
        let [prompt, command, output] = [Part::Prompt, Part::Command, Part::Output].map(&mut read);
        (prompt, command, output, block.status)
    }
}

fn record(
    prompt: &str,
    command: &str,
    output: &str,
    status: i32,
) -> (String, String, String, Option<i32>) {
    let text = str::to_owned;
    (text(prompt), text(command), text(output), Some(status))
}

/// `Activate.ps1` of `python -m venv` keeps the prompt under another name, writes its own part and
/// calls it. A profile that is loaded again defines a new one. Importing PSReadLine again replaces
/// the function that reads a line.
#[test]
fn a_function_replaced_after_the_start_keeps_the_records() {
    const ACTIVATE: &str = "Copy-Item Function:prompt Function:_OLD_PROMPT; \
        function global:prompt { Write-Host -NoNewline '(venv) '; _OLD_PROMPT }";
    const DEACTIVATE: &str = "Copy-Item Function:_OLD_PROMPT Function:prompt";
    let fail = |text: &str, code| format!("cmd /c \"echo {text}& exit {code}\"");
    for exe in shells() {
        for (change, prompt) in [
            (ACTIVATE, "(venv) mine>"),
            ("function global:prompt { 'new> ' }", "new>"),
            ("Import-Module PSReadLine -Force", "mine>"),
        ] {
            let mut s = Session::start(&exe, PROMPT, INTEGRATION);
            s.wait("prompt", |raw, _| raw.contains("133;B"));
            s.run(change);
            // The prompt on the screen may come from before the change was seen.
            s.run("echo first");
            assert_eq!(s.last().1, "echo first", "{} {change}", s.name);
            assert_eq!(s.last().2, "first", "{} {change}", s.name);
            for code in [3, 0] {
                let line = fail("second", code);
                s.run(&line);
                let expected = record(prompt, &line, "second", code);
                assert_eq!(s.last(), expected, "{} {change}", s.name);
            }
            s.run("cd $env:SystemRoot");
            let root = std::env::var("SystemRoot").unwrap();
            let (folder, _) = s.term.shell_directory();
            assert!(
                folder.eq_ignore_ascii_case(&root),
                "{} {change}: {folder}",
                s.name
            );
            if change == ACTIVATE {
                s.run(DEACTIVATE);
                let line = fail("third", 4);
                s.run(&line);
                assert_eq!(s.last(), record("mine>", &line, "third", 4), "{}", s.name);
            }
        }
    }
}

// ConPTY can advance the cursor over the last blank instead of writing a space.
fn user_prompt_ready(term: &Terminal) -> bool {
    term.cursor() == (0, "mine> ".len()) && term.row_text(0).trim_end_matches(' ') == "mine>"
}

#[test]
fn user_prompt_requires_both_the_text_and_the_input_position() {
    for suffix in [b" ".as_slice(), b"\x1b[1C"] {
        let mut term = Terminal::new(120, 40, Default::default());
        term.feed(b"mine>");
        assert!(!user_prompt_ready(&term));
        term.feed(suffix);
        assert!(user_prompt_ready(&term));
        term.feed(b"\x1b[1C");
        assert!(!user_prompt_ready(&term));
    }
    let mut term = Terminal::new(120, 40, Default::default());
    term.feed(b"else> ");
    assert!(!user_prompt_ready(&term));
}

/// App control policies run the script in this mode, where it cannot write the marks.
#[test]
fn constrained_language_keeps_the_prompt_of_the_user() {
    let file = std::env::temp_dir().join(format!("hayatty-clm-{}.txt", std::process::id()));
    std::fs::write(&file, INTEGRATION).unwrap();
    let load = format!(
        "$text = [IO.File]::ReadAllText('{}')\n\
         $ExecutionContext.SessionState.LanguageMode = 'ConstrainedLanguage'\nInvoke-Expression $text",
        file.display()
    );
    for exe in shells() {
        let mut s = Session::start(&exe, PROMPT, &load);
        s.wait("prompt", |_, term| user_prompt_ready(term));
        s.keys("\"errors=$($Error.Count)\"\r");
        s.wait("answer", |_, term| {
            (0..40).any(|r| term.row_text(r).starts_with("errors="))
        });
        let rows = s.rows();
        assert_eq!(
            rows[..2],
            ["mine> \"errors=$($Error.Count)\"", "errors=0"],
            "{}",
            s.name
        );
        assert_eq!(rows[2], "mine>", "{}", s.name);
    }
    std::fs::remove_file(file).unwrap();
}

/// The exit code has no variable until the first program has run.
#[test]
fn strict_mode_keeps_the_prompt_and_the_record_of_a_failed_cmdlet() {
    let profile = format!("Set-StrictMode -Version Latest\n{PROMPT}");
    for exe in shells() {
        let mut s = Session::start(&exe, &profile, INTEGRATION);
        s.wait("prompt", |raw, _| raw.contains("133;B"));
        for (line, output, status) in [
            ("Write-Error boom -ErrorAction SilentlyContinue", "", 1),
            ("\"errors=$($Error.Count)\"", "errors=1", 0),
            ("cmd /c exit 7", "", 7),
            ("Write-Error boom -ErrorAction SilentlyContinue", "", 7),
            ("\"errors=$($Error.Count)\"", "errors=2", 0),
        ] {
            s.run(line);
            assert_eq!(
                s.last(),
                record("mine>", line, output, status),
                "{}",
                s.name
            );
        }
    }
}

#[test]
fn loading_the_integration_needs_no_psreadline_cmdlets() {
    assert!(!INTEGRATION.contains("-PSReadLine"));
    assert!(!INTEGRATION.contains("Get-Command"));
}

#[test]
fn the_first_prompt_precedes_key_setup_and_reloads_keep_the_fallback() {
    let profile = r#"
        if (![Microsoft.PowerShell.PSConsoleReadLine].GetMethod('AcceptSuggestion')) {
            [Console]::Write('NO_PREDICTIONS')
            exit
        }
        Set-PSReadLineKeyHandler -Key Tab -Function BackwardKillWord
        if ((Get-PSReadLineOption).PSObject.Properties['PredictionViewStyle']) {
            Set-PSReadLineOption -PredictionViewStyle ListView
        }
        function global:prompt {
            $binding = [Microsoft.PowerShell.PSConsoleReadLine]::GetKeyHandlers($true, $false) |
                Where-Object Key -eq 'Tab'
            if ($binding.Function -eq 'BackwardKillWord') { 'before> ' }
            elseif ((Get-PSReadLineOption).PredictionViewStyle -eq 'ListView') { 'list> ' }
            else { 'after> ' }
        }
    "#;
    for exe in shells() {
        let mut s = Session::start(&exe, profile, INTEGRATION);
        s.wait("prompt", |raw, _| {
            raw.contains("133;B") || raw.contains("NO_PREDICTIONS")
        });
        if String::from_utf8_lossy(&s.raw).contains("NO_PREDICTIONS") {
            continue;
        }
        s.run("echo first word\t");
        assert_eq!(s.last(), record("before>", "echo first", "first", 0));
        s.run("echo second word\t");
        assert_eq!(s.last(), record("after>", "echo second", "second", 0));
        for change in [
            "function global:prompt { 'again> ' }",
            "Import-Module PSReadLine -Force",
        ] {
            s.run(change);
            // A profile can have drawn the replacement prompt before the reader could wrap it.
            s.run("echo third word\t");
            assert_eq!(s.last().1, "echo third", "{change}");
            s.run("echo next word\t");
            assert_eq!(
                s.last(),
                record("again>", "echo next", "next", 0),
                "{change}"
            );
        }
    }
}

#[test]
fn the_profile_decides_the_keys_and_the_predictions() {
    let editor = "[Microsoft.PowerShell.PSConsoleReadLine]";
    let picker =
        format!("Set-PSReadLineKeyHandler -Key Tab -ScriptBlock {{ {editor}::Insert('PICKED') }}");
    for exe in shells() {
        for (profile, keys, expected) in [
            (&*picker, "zz\t", "mine> zzPICKED"),
            (
                "Set-PSReadLineKeyHandler -Key Tab -Function BackwardKillWord",
                "one two\t",
                "mine> one",
            ),
            (
                "Set-PSReadLineKeyHandler -Key RightArrow -Function ForwardWord",
                "one two\x1b[H\x1b[CX",
                "mine> oneX two",
            ),
            (
                "Set-PSReadLineOption -PredictionSource None",
                "\"$((Get-PSReadLineOption).PredictionSource)\"\r",
                "None",
            ),
            // Nothing is set up, and the modes have a completion of their own.
            (
                "Set-PSReadLineOption -EditMode Windows",
                "Get-ChildIte\t",
                "mine> Get-ChildItem",
            ),
            (
                "Set-PSReadLineOption -EditMode Emacs",
                "Get-ChildIte\t",
                "mine> Get-ChildItem",
            ),
        ] {
            let skip = format!(
                "if (!{editor}.GetMethod('AcceptSuggestion')) {{ [Console]::Write('NO_PREDICTIONS'); exit }}"
            );
            let mut s = Session::start(&exe, &format!("{PROMPT}{skip}\n{profile}"), INTEGRATION);
            s.wait("prompt", |raw, _| {
                raw.contains("133;B") || raw.contains("NO_PREDICTIONS")
            });
            if String::from_utf8_lossy(&s.raw).contains("NO_PREDICTIONS") {
                break;
            }
            s.keys(keys);
            s.wait(expected, |_, term| {
                (0..40).any(|row| term.row_text(row).trim_end() == expected)
            });
        }
    }
}

/// What PowerShell and PSReadLine do with the prompt that is there at the start.
#[test]
fn a_wrapped_prompt_looks_like_the_one_of_the_user() {
    const RED: &str = "\x1b[91m";
    for exe in shells() {
        let mut s = Session::start(&exe, "", INTEGRATION);
        s.wait("prompt", |raw, _| raw.contains("133;B"));
        s.keys(")");
        s.wait("red prompt", |raw, _| raw.contains(RED));
        s.keys("\x1b");
        s.wait("empty line", |_, term| {
            let (row, _) = term.cursor();
            term.row_text(row).trim_end().ends_with('>')
        });
        s.keys("Wait-Debugger; 'x'\r");
        s.wait("debugger", |_, term| {
            (0..40).any(|row| {
                let text = term.row_text(row);
                text.starts_with("[DBG]: PS ") && text.trim_end().ends_with(">>")
            })
        });
        s.keys("c\r");
        s.wait("end of the debugger", |_, term| {
            let (row, _) = term.cursor();
            let text = term.row_text(row);
            text.starts_with("PS ") && !text.trim_end().ends_with(">>")
        });
        // A new prompt takes the text for errors along. A choice of the user stays.
        let show = "\"[$((Get-PSReadLineOption).PromptText)]\"";
        for (line, text) in [
            ("function global:prompt { 'new# ' }", "[# ]"),
            (
                "function global:prompt { Get-Date | Out-Null; 'cmd> ' }",
                "[]",
            ),
            ("function global:prompt { 'A> '; 'B' }", "[> ]"),
            (
                "Set-PSReadLineOption -PromptText '? '; function global:prompt { 'own$ ' }",
                "[? ]",
            ),
        ] {
            s.run(line);
            s.run(show);
            assert_eq!(s.last().2, text, "{}: {line}", s.name);
        }
        let mut s = Session::start(&exe, "function global:prompt { 'A> '; 'B' }", INTEGRATION);
        s.wait("prompt", |raw, _| raw.contains("133;B"));
        assert_eq!(s.rows(), ["A>"], "{}", s.name);
    }
}

/// A shared folder and a drive of `New-PSDrive` have names that only PowerShell understands.
#[test]
fn the_folder_is_the_one_that_other_programs_can_open() {
    let root = std::env::var("SystemRoot").unwrap();
    let shared = format!(r"\\localhost\{}", root.replacen(':', "$", 1));
    let drives = "foreach ($name in 'proj', 'Q') { \
        New-PSDrive -Name $name -PSProvider FileSystem -Root $env:SystemRoot | Out-Null }";
    let deep = std::env::temp_dir().join(format!("hayatty-deep-{}", std::process::id()));
    // Each character takes nine bytes in the mark.
    let long = deep
        .join("\u{6df1}".repeat(240))
        .join("\u{3044}".repeat(240));
    for exe in shells() {
        let mut s = Session::start(&exe, &format!("{PROMPT}{drives}"), INTEGRATION);
        s.wait("prompt", |raw, _| raw.contains("133;B"));
        let folder = format!(r"{root}\System32");
        let mut places = vec![
            (r"proj:\System32".to_owned(), folder.clone()),
            (r"Q:\System32".to_owned(), folder),
        ];
        // An account without administrative rights cannot open this share.
        if std::path::Path::new(&shared).is_dir() {
            places.push((shared.clone(), shared.clone()));
        }
        // Outside the file system, the last folder stays. A path of a share needs a folder to start from.
        let last = places.last().unwrap().1.clone();
        places.push(("HKCU:".to_owned(), last));
        for (place, folder) in places {
            s.run(&format!("cd '{place}'"));
            let (seen, _) = s.term.shell_directory();
            assert!(
                seen.eq_ignore_ascii_case(&folder),
                "{} {place}: {seen}",
                s.name
            );
        }
        std::fs::create_dir_all(&long).unwrap();
        s.run(&format!("cd -LiteralPath '{}'; $?", long.display()));
        // Windows can turn long paths off.
        let moved = s.last().2.ends_with("True");
        // No program can start in such a folder. The record of the shell itself goes on.
        let line = "'here'; Write-Error x -ErrorAction SilentlyContinue";
        s.run(line);
        let expected = record("mine>", line, "here", 1);
        assert_eq!(s.last(), expected, "{} {moved}", s.name);
        s.run("cd C:/");
        std::fs::remove_dir_all(&deep).unwrap();
    }
}
