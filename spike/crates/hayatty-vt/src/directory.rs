//! OSC 7 and OSC 9;9 report locations independently of the prompt and launch checks.
use crate::{Outcome, Terminal};

pub struct DirectoryReport {
    raw: Box<str>,
    host: std::ops::Range<usize>,
    // Literal paths already live in the report kept for detecting repeats.
    decoded: Option<Box<str>>,
}

impl DirectoryReport {
    pub fn path(&self) -> &str {
        self.decoded
            .as_deref()
            .unwrap_or(&self.raw[self.host.end..])
    }

    /// Checks only the host. The launch worker still verifies the volume and path.
    pub fn is_local(&self, hostname: &str) -> bool {
        let host = &self.raw[self.host.clone()];
        host.is_empty()
            || host.eq_ignore_ascii_case("localhost")
            || host.eq_ignore_ascii_case(hostname)
    }
}

impl Terminal {
    pub fn directory_report(&self) -> Option<&DirectoryReport> {
        self.pext.directory.as_deref()
    }

    pub fn take_directory_change(&mut self) -> bool {
        std::mem::take(&mut self.pext.directory_changed)
    }

    pub(crate) fn clear_directory_report(&mut self) {
        self.pext.directory_changed |= self.pext.directory.take().is_some();
    }

    #[cfg(windows)]
    pub(crate) fn osc_windows_directory(&mut self, bytes: &[u8]) -> Outcome {
        // The documentation of ConEmu and of Windows Terminal puts the path in quotes.
        let bytes = match bytes {
            [b'"', path @ .., b'"'] => path,
            _ => bytes,
        };
        if self
            .directory_report()
            .is_some_and(|d| d.raw.as_bytes() == bytes)
        {
            return Outcome::Executed;
        }
        let Ok(path) = std::str::from_utf8(bytes) else {
            return Outcome::Malformed;
        };
        if !windows_path(path) {
            return Outcome::Malformed;
        }
        self.pext.directory = Some(Box::new(DirectoryReport {
            raw: path.into(),
            host: 0..0,
            decoded: None,
        }));
        self.pext.directory_changed = true;
        Outcome::Executed
    }

    pub(crate) fn osc_directory(&mut self, bytes: &[u8]) -> Outcome {
        if bytes.is_empty() {
            self.clear_directory_report();
            return Outcome::Executed;
        }
        if self
            .directory_report()
            .is_some_and(|d| d.raw.as_bytes() == bytes)
        {
            return Outcome::Executed;
        }
        let Ok(uri) = std::str::from_utf8(bytes) else {
            return Outcome::Malformed;
        };
        let Some((scheme, rest)) = uri.split_once("://") else {
            return Outcome::Malformed;
        };
        let Some(slash) = rest.find('/') else {
            return Outcome::Malformed;
        };
        let (host, path) = rest.split_at(slash);
        let file = scheme.eq_ignore_ascii_case("file");
        if !(file || scheme.eq_ignore_ascii_case("kitty-shell-cwd"))
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
            || (file && path.contains(['?', '#']))
        {
            return Outcome::Malformed;
        }
        // kitty-shell-cwd carries the shell's literal UTF-8 path, including any '%'.
        let decoded = if file && path.contains('%') {
            let Some(decoded) = crate::commands::percent_decode(path) else {
                return Outcome::Malformed;
            };
            Some(decoded.into_boxed_str())
        } else {
            None
        };
        let path = decoded.as_deref().unwrap_or(path);
        if path.starts_with("//")
            || path.contains('\\')
            || path.split('/').any(|p| p == "..")
            || matches!(path.split('/').nth(1), Some("net" | "Network"))
            || crate::title::unsafe_label(path)
        {
            return Outcome::Malformed;
        }
        let start = uri.len() - rest.len();
        self.pext.directory = Some(Box::new(DirectoryReport {
            raw: uri.into(),
            host: start..start + slash,
            decoded,
        }));
        self.pext.directory_changed = true;
        Outcome::Executed
    }
}

// Accept only drive-absolute syntax. The launch worker checks the drive and
// each component on disk. Never consult a filesystem on the output path.
#[cfg(any(windows, test))]
fn windows_path(path: &str) -> bool {
    let [drive, b':', b'\\' | b'/', ..] = path.as_bytes() else {
        return false;
    };
    if !drive.is_ascii_alphabetic() || crate::title::unsafe_label(path) {
        return false;
    }
    let mut parts = path[3..].split(['\\', '/']).peekable();
    while let Some(part) = parts.next() {
        if part.is_empty() {
            return parts.peek().is_none();
        }
        if part.ends_with(['.', ' ']) || part.contains([':', '*', '?', '"', '<', '>', '|']) {
            return false;
        }
        // Windows also treats device names with an extension as devices.
        let stem = part.split('.').next().unwrap().trim_end_matches(' ');
        if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "CLOCK$"]
            .iter()
            .any(|s| stem.eq_ignore_ascii_case(s))
        {
            return false;
        }
        if let Some((prefix, number)) = stem.split_at_checked(3)
            && (prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT"))
            && (matches!(number.as_bytes(), [b'0'..=b'9']) || matches!(number, "¹" | "²" | "³"))
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use crate::Terminal;

    #[test]
    fn windows_reports_require_an_unambiguous_drive_path() {
        for path in [r"C:\", r"d:/猫 次/%20", r"D:\src\a;b\", r"E:\conifer\com11"] {
            assert!(super::windows_path(path), "{path:?}");
        }
        for path in [
            "",
            "relative",
            r"C:relative",
            r"\root",
            r"\\host\share",
            r"\\?\C:\dir",
            r"\\.\PhysicalDrive0",
            r"C:\a\..\b",
            r"C:\a\\b",
            r"C:\a:stream",
            r"C:\a.",
            r"C:\NUL.txt",
            r"C:\conin$",
            r"C:\com1\x",
            r"C:\LPT²",
            "D:\\x\u{202e}y",
            "D:\\x\u{85}y",
        ] {
            assert!(!super::windows_path(path), "{path:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn conemu_directory_reports_survive_splits_and_leave_notifications_alone() {
        let path = r"C:\demo\猫 next%20dir";
        let quoted = format!("\"{path}\"");
        for (end, sent) in [
            ("\x07", path),
            ("\x1b\\", path),
            ("\x07", &quoted),
            ("\x1b\\", &quoted),
        ] {
            let report = format!("\x1b]9;9;{sent}{end}");
            for i in 0..=report.len() {
                let mut t = Terminal::new(20, 3, Default::default());
                t.feed(b"\x1b]9;Done\x07\x1b]9;4;1;42\x07");
                let (head, tail) = report.as_bytes().split_at(i);
                for part in [head, tail] {
                    assert!(part.is_empty() || t.is_tab_status_run(part), "{i}");
                    t.feed(part);
                }
                assert!(t.take_directory_change());
                assert_eq!(t.directory_report().unwrap().path(), path);
                t.feed(report.as_bytes());
                assert!(!t.take_directory_change());
                assert_eq!(t.progress(), Some(crate::Progress::Running(42)));
                assert_eq!(t.take_notification().unwrap().body, "Done");
                assert!(!t.has_bell());
                assert!(t.commands().is_empty());
                assert_eq!(t.shell_directory(), ("", 0));
                t.feed(b"\x1b]133;A;cwd=D:\\new\x07");
                assert_eq!(t.shell_directory(), (r"D:\new", 1));
                assert!(t.take_directory_change());
                assert!(t.directory_report().is_none());
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn invalid_conemu_reports_preserve_the_last_good_path() {
        let mut t = Terminal::new(20, 3, Default::default());
        t.feed(b"\x1b]9;9;C:\\old\x07\x1b]9;9;D:\\ok\x07");
        assert!(t.take_directory_change());
        for invalid in [
            b"\x1b]9;9;\x07".as_slice(),
            b"\x1b]9;9;C:\\a\nb\x07",
            b"\x1b]9;9;D:\\bad\xff\x1b\\",
            b"\x1b]9;9;D:\\bad\x18",
            b"\x1b]9;9;\\\\other\\share\x07",
            b"\x1b]9;9;\"\\\\other\\share\"\x07",
            b"\x1b]9;9;\"D:\\bad\x07",
            b"\x1b]9;9;D:\\bad\"\x07",
            b"\x1b]9;9;\"\"D:\\bad\"\"\x07",
            b"\x1b]9;9;\"\"\x07",
            b"\x1b]9;9;\"\x07",
            format!("\x1b]9;9;D:\\{}\x07", "a".repeat(crate::OSC_MAX_BYTES)).as_bytes(),
        ] {
            t.feed(invalid);
            assert!(!t.take_directory_change());
            assert!(t.take_notification().is_none());
            assert_eq!(t.directory_report().unwrap().path(), r"D:\ok");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn conemu_reports_are_not_directory_hints_or_notifications() {
        let mut t = Terminal::new(20, 3, Default::default());
        t.feed(b"\x1b]9;9;C:\\demo\x07");
        assert!(t.take_notification().is_none());
        assert!(t.directory_report().is_none());
    }

    #[test]
    fn directory_reports_do_not_start_commands_or_prompts() {
        for uri in [
            "\x1b]7;file://localhost/tmp/%E7%8C%AB%20%2520\x1b\\",
            "\x1b]7;kitty-shell-cwd://localhost/tmp/猫 %20\x07",
            "\x1b]7;kitty-shell-cwd://localhost/tmp/猫 %20\x1b\\",
        ] {
            check_directory_report(uri.as_bytes());
        }
    }

    fn check_directory_report(uri: &[u8]) {
        for i in 0..=uri.len() {
            let mut t = Terminal::new(10, 3, Default::default());
            t.feed(b"\x1b]7;file://localhost/tmp/old\x07");
            assert!(t.take_directory_change());
            for part in [&uri[..i], &uri[i..]] {
                assert!(part.is_empty() || t.is_tab_status_run(part));
                t.feed(part);
            }
            assert_eq!(t.shell_directory(), ("", 0));
            assert!(t.commands().is_empty());
            assert!(t.take_directory_change());
            let d = t.directory_report().unwrap();
            assert_eq!(d.path(), "/tmp/猫 %20");
            assert!(d.is_local("this-host"));
            for _ in 0..1000 {
                t.feed(uri);
                assert!(!t.take_directory_change());
            }
            t.feed(b"\x1b]133;A;cwd=/new\x07");
            assert!(t.take_directory_change());
            assert!(t.directory_report().is_none());
            assert_eq!(t.shell_directory(), ("/new", 1));
        }
    }

    #[test]
    fn kitty_and_file_reports_treat_percent_escapes_differently() {
        let mut t = Terminal::new(10, 3, Default::default());
        for (scheme, path) in [
            ("file", "/tmp/next dir%20"),
            ("kitty-shell-cwd", "/tmp/next%20dir%2520"),
            ("file", "/tmp/next dir%20"),
        ] {
            t.feed(format!("\x1b]7;{scheme}:///tmp/next%20dir%2520\x07").as_bytes());
            assert_eq!(t.directory_report().unwrap().path(), path);
        }
        t.feed(b"\x1b]7;kitty-shell-cwd:///tmp/%#?\x07");
        assert_eq!(t.directory_report().unwrap().path(), "/tmp/%#?");
    }

    #[test]
    fn empty_reports_clear_only_the_reported_directory_at_the_terminator() {
        let report = b"\x1b]7;file://localhost/tmp/old\x07";
        for clear in [b"\x1b]7;\x07".as_slice(), b"\x1b]7;\x1b\\"] {
            for split in 0..=clear.len() {
                let mut t = Terminal::new(20, 3, Default::default());
                t.feed(b"\x1b]133;A;cwd=/start\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
                t.feed(b"one\r\ntwo\r\nthree\r\nfour");
                let cursor = t.cursor_position();
                t.feed(report);
                assert!(t.take_directory_change());
                let (head, tail) = clear.split_at(split);
                assert!(head.is_empty() || t.is_tab_status_run(head));
                t.feed(head);
                if !tail.is_empty() {
                    assert_eq!(t.directory_report().unwrap().path(), "/tmp/old");
                    assert!(!t.take_directory_change());
                    assert!(t.is_tab_status_run(tail));
                    t.feed(tail);
                }
                assert!(t.directory_report().is_none());
                assert!(t.take_directory_change());
                t.feed(clear);
                assert!(!t.take_directory_change());
                assert_eq!(t.shell_directory(), ("/start", 1));
                assert_eq!(t.cursor_position(), cursor);
                assert_eq!(t.commands().len(), 1);
                assert!(t.commands()[0].end.is_none());
                assert_eq!(t.commands()[0].cwd, "/start");
                let output = t.commands()[0].output;
                assert_eq!(t.extract_text(output, cursor), "one\ntwo\nthree\nfour");
                assert!(!t.has_bell());
                t.feed(report);
                assert!(t.take_directory_change());
                assert_eq!(t.directory_report().unwrap().path(), "/tmp/old");
            }
        }
    }

    #[test]
    fn incomplete_or_invalid_reports_do_not_clear_the_directory() {
        let mut t = Terminal::new(20, 3, Default::default());
        t.feed(b"\x1b]7;file:///tmp/old\x07");
        assert!(t.take_directory_change());
        for invalid in [
            "\x1b]7\x07",
            "\x1b]7\x1b\\",
            "\x1b]07;\x07",
            "\x1b]7;;\x07",
            "\x1b]7; \x07",
            "\x1b]7;\n\x07",
            "\x1b]7;file:///tmp/%GG\x07",
            "\x1b]7;kitty-shell-cwd://localhost\x07",
            "\x1b]7;kitty-shell-cwd://user@localhost/tmp\x07",
            "\x1b]7;kitty-shell-cwd:///tmp/\n\x07",
            "\x1b]7;kitty-shell-cwd:///tmp/\u{202e}\x07",
            "\x1b]7;kitty-shell-cwd:///tmp/\\x\x07",
            "\x1b]7;kitty-shell-cwd:////share\x07",
            "\x1b]7;kitty-shell-cwd:///tmp/../net/server\x07",
            "\x1b]7;kitty-shell-cwd:///net/server\x07",
            "\x1b]7;kitty-shell-cwd:///Network/Servers/a\x07",
            "\x1b]7;unknown:///tmp\x07",
            "\x1b]7;\x18",
            "\x1b]7;\x1a",
            "\x1b]7;\x1b[m",
            &format!("\x1b]7;file:///{}\x07", "x".repeat(crate::OSC_MAX_BYTES)),
        ] {
            t.feed(invalid.as_bytes());
            assert_eq!(t.directory_report().unwrap().path(), "/tmp/old");
            assert!(!t.take_directory_change());
        }
    }

    #[test]
    fn directory_reports_reject_ambiguous_paths_and_keep_hosts_separate() {
        let mut t = Terminal::new(10, 3, Default::default());
        for path in [
            "/tmp/foo%",
            "/tmp/%0",
            "/tmp/%GG",
            "/tmp/%FF",
            "/tmp/\n",
            "/tmp/%0D",
            "/tmp/%00",
            "/tmp/%E2%80%AE",
            "/tmp/a?q",
            "/tmp/#id",
            "/tmp/%5C",
            "//share",
            "/%2fshare",
            "/tmp/../net/server",
            "/net/server",
            "/Network/Servers/a",
        ] {
            t.feed(format!("\x1b]7;file://{path}\x07").as_bytes());
            assert!(t.directory_report().is_none(), "{path:?}");
        }
        for (host, local) in [
            ("", true),
            ("LocalHost", true),
            ("MY-MAC", true),
            ("other", false),
        ] {
            for scheme in ["file", "kitty-shell-cwd"] {
                t.feed(format!("\x1b]7;{scheme}://{host}/tmp\x07").as_bytes());
                assert!(t.take_directory_change());
                let d = t.directory_report().unwrap();
                assert_eq!(d.path(), "/tmp");
                assert_eq!(d.is_local("my-mac"), local);
            }
        }
        t.feed(b"\x1b]7;file:///tmp\x07\x1b]7;file:///x\x18");
        assert_eq!(t.directory_report().unwrap().path(), "/tmp");
        t.feed(b"\x1bc");
        assert!(t.directory_report().is_none());
    }
}
