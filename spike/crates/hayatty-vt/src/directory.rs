//! OSC 7 reports a location, not a prompt or permission to use a path.
use crate::{Outcome, Terminal};

pub struct DirectoryReport {
    uri: Box<str>,
    path: String,
}

impl DirectoryReport {
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn is_local(&self, hostname: &str) -> bool {
        let host = self.uri[7..].split('/').next().unwrap_or_default();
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
        let host = &rest[..slash];
        if !scheme.eq_ignore_ascii_case("file")
            || !host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
            || rest.contains(['?', '#'])
        {
            return Outcome::Malformed;
        }
        let Some(path) = crate::commands::percent_decode(&rest[slash..]) else {
            return Outcome::Malformed;
        };
        if path.starts_with("//") || path.contains('\\')
            || path.split('/').any(|p| p == "..")
            || matches!(path.split('/').nth(1), Some("net" | "Network"))
            || path.chars().any(|c| c.is_control() || matches!(c,
              '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')) {
            return Outcome::Malformed;
        }
        self.pext.directory = Some(Box::new(DirectoryReport {
            uri: uri.into(),
            path,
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
        let uri = b"\x1b]7;file://localhost/tmp/%E7%8C%AB%20%2520\x1b\\";
        for i in 0..=uri.len() {
            let mut t = Terminal::new(10, 3, Default::default());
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
            t.feed(format!("\x1b]7;file://{host}/tmp\x07").as_bytes());
            let d = t.directory_report().unwrap();
            assert_eq!(d.path(), "/tmp");
            assert_eq!(d.is_local("my-mac"), local);
        }
        t.feed(b"\x1b]7;file:///tmp\x07\x1b]7;file:///x\x18");
        assert_eq!(t.directory_report().unwrap().path(), "/tmp");
        t.feed(b"\x1bc");
        assert!(t.directory_report().is_none());
    }
}
