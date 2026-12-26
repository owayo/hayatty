//! OSC 7 reports a location, not a prompt or permission to use a path.
use crate::{Outcome, Terminal};

pub struct DirectoryReport {
    uri: Box<str>,
    host: std::ops::Range<usize>,
    // Literal paths already live in the URI kept for detecting repeats.
    decoded: Option<Box<str>>,
}

impl DirectoryReport {
    pub fn path(&self) -> &str {
        self.decoded
            .as_deref()
            .unwrap_or(&self.uri[self.host.end..])
    }

    pub fn is_local(&self, hostname: &str) -> bool {
        let host = &self.uri[self.host.clone()];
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

    pub(crate) fn osc_directory(&mut self, bytes: &[u8]) -> Outcome {
        if bytes.is_empty() {
            self.clear_directory_report();
            return Outcome::Executed;
        }
        if self
            .directory_report()
            .is_some_and(|d| d.uri.as_bytes() == bytes)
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
            uri: uri.into(),
            host: start..start + slash,
            decoded,
        }));
        self.pext.directory_changed = true;
        Outcome::Executed
    }
}

#[cfg(test)]
mod tests {
    use crate::Terminal;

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
