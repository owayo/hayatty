use hayatty_vt::OSC_MAX_BYTES;
use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq)]
pub(crate) enum Destination {
    Web(String),
    File(String),
}

impl Destination {
    pub(super) fn parse(uri: &str) -> Option<Self> {
        Self::parse_with_hostname(uri, crate::shell::local_hostname)
    }

    fn parse_with_hostname(uri: &str, hostname: impl FnOnce() -> String) -> Option<Self> {
        if uri.len() > OSC_MAX_BYTES || unsafe_text(uri) || uri.contains('\\') {
            return None;
        }
        if let Some((scheme, address)) = uri.split_once(':')
            && scheme.eq_ignore_ascii_case("mailto")
            && !address.split('?').next()?.is_empty()
            && !address.contains(char::is_whitespace)
        {
            return Some(Self::Web(uri.into()));
        }
        let (scheme, rest) = uri.split_once("://")?;
        if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") {
            let host = rest.split(['/', '?', '#']).next()?;
            if host.is_empty() || host.contains('@') || uri.contains(char::is_whitespace) {
                return None;
            }
            return Some(Self::Web(uri.into()));
        }
        if !scheme.eq_ignore_ascii_case("file") {
            return None;
        }
        let (host, path) = rest.split_once('/')?;
        // Match OSC 7 without looking up remote names or guessing DNS suffixes.
        if !host.is_empty()
            && !host.eq_ignore_ascii_case("localhost")
            && !host.eq_ignore_ascii_case(&hostname())
        {
            return None;
        }
        if path.contains(['?', '#']) {
            return None;
        }
        let mut bytes = path.bytes();
        let mut raw = Vec::with_capacity(path.len());
        while let Some(b) = bytes.next() {
            raw.push(if b == b'%' {
                let hi = char::from(bytes.next()?).to_digit(16)?;
                let lo = char::from(bytes.next()?).to_digit(16)?;
                (hi * 16 + lo) as u8
            } else {
                b
            });
        }
        let path = String::from_utf8(raw).ok()?;
        if unsafe_text(&path) || path.starts_with('/') || path.contains('\\') {
            return None;
        }
        #[cfg(windows)]
        {
            // Accept local drive paths only. Exclude UNC, device paths and streams.
            if !matches!(path.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', b'/', ..])
                || path[2..].contains(':')
            {
                return None;
            }
            Some(Self::File(path.replace('/', "\\")))
        }
        #[cfg(target_os = "macos")]
        Some(Self::File(format!("/{path}")))
    }

    // Resolve against the tab's directory, never the terminal process's cwd.
    // Filesystem access waits until mouse-up, even on a network-backed volume.
    pub(super) fn path(path: &str, cwd: &Path) -> Option<Self> {
        if path.is_empty()
            || path.len() > OSC_MAX_BYTES
            || unsafe_text(path)
            || path.starts_with("//")
            || path.starts_with("\\\\")
        {
            return None;
        }
        let absolute = if let Some(relative) = path.strip_prefix("~/") {
            std::env::home_dir()?.join(relative)
        } else if Path::new(path).is_absolute() {
            PathBuf::from(path)
        } else {
            let relative = path.starts_with("./")
                || path.starts_with("../")
                || (cfg!(windows) && (path.starts_with(r".\") || path.starts_with(r"..\")))
                || (path.contains(['/', '\\']) && Path::new(path).extension().is_some());
            if !relative {
                return None;
            }
            cwd.join(path)
        };
        local_path(&absolute).map(Self::File)
    }

    pub(crate) fn checked(self) -> Option<Self> {
        let Self::File(path) = self else {
            return Some(self);
        };
        let real = std::fs::canonicalize(path).ok()?;
        let meta = real.metadata().ok()?;
        if !(meta.is_file() || meta.is_dir()) {
            return None;
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.is_file() && meta.permissions().mode() & 0o111 != 0 {
                return None;
            }
        }
        let ext = real
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        #[cfg(windows)]
        if matches!(
            ext.as_str(),
            "js" | "py" | "pyw" | "reg" | "msp" | "msix" | "application" | "gadget"
        ) {
            return None;
        }
        if matches!(
            ext.as_str(),
            "app"
                | "action"
                | "command"
                | "pkg"
                | "mpkg"
                | "scpt"
                | "applescript"
                | "workflow"
                | "terminal"
                | "tool"
                | "webloc"
                | "inetloc"
                | "mobileconfig"
                | "jar"
                | "desktop"
                | "sh"
                | "zsh"
                | "bash"
                | "run"
                | "exe"
                | "msi"
                | "com"
                | "ps1"
                | "bat"
                | "cmd"
                | "scr"
                | "lnk"
                | "url"
                | "pif"
                | "vbs"
                | "vbe"
                | "hta"
                | "wsf"
                | "wsh"
                | "cpl"
                | "msc"
                | "jse"
        ) {
            return None;
        }
        local_path(&real).map(Self::File)
    }

    pub(crate) fn preview(&self) -> &str {
        match self {
            Self::Web(s) | Self::File(s) => s,
        }
    }
}

// Return a column, not a byte offset, so selection and hover use the same path.
pub(super) fn path_end(token: &[char]) -> usize {
    let number = |s: &[char]| !s.is_empty() && s.iter().all(char::is_ascii_digit);
    for (i, &ch) in token.iter().enumerate() {
        if ch == ':' {
            let suffix = &token[i + 1..];
            let line = suffix.split(|&c| c == ':').next().unwrap_or_default();
            if number(line) {
                return i;
            }
        }
    }
    if let Some(body) = token.strip_suffix(&[')'])
        && let Some(i) = body.iter().rposition(|&c| c == '(')
    {
        let mut fields = body[i + 1..].split(|&c| c == ',');
        if fields.next().is_some_and(number)
            && fields.next().is_none_or(number)
            && fields.next().is_none()
        {
            return i;
        }
    }
    token.len()
}

fn unsafe_text(text: &str) -> bool {
    text.chars()
        .any(|c| c.is_control() || matches!(c, '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}' | '\u{2066}'..='\u{2069}' | '\u{feff}'))
}

fn local_path(path: &Path) -> Option<String> {
    let s = path.to_str()?;
    if !path.is_absolute() || unsafe_text(s) {
        return None;
    }
    #[cfg(windows)]
    {
        let s = s.strip_prefix(r"\\?\").unwrap_or(s);
        if !matches!(
            s.as_bytes(),
            [b'a'..=b'z' | b'A'..=b'Z', b':', b'/' | b'\\', ..]
        ) || s[2..].contains(':')
        {
            return None;
        }
        Some(s.replace('/', "\\"))
    }
    #[cfg(target_os = "macos")]
    Some(s.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_suffixes_do_not_consume_drive_letters_or_other_parentheses() {
        for (s, path) in [
            ("src/app.rs:3:use", "src/app.rs"),
            ("src/app.rs:3:5:use", "src/app.rs"),
            (r"C:\src\app.rs(12,5)", r"C:\src\app.rs"),
            ("src/app.rs(12)", "src/app.rs"),
            ("src/app.rs(copy)", "src/app.rs(copy)"),
            ("src/app.rs(1,2,3)", "src/app.rs(1,2,3)"),
        ] {
            let token: Vec<_> = s.chars().collect();
            assert_eq!(token[..path_end(&token)].iter().collect::<String>(), path);
        }
    }

    #[test]
    fn file_uri_accepts_only_the_exact_local_hostname_ignoring_case() {
        #[cfg(windows)]
        let path = "C:/work/a.txt";
        #[cfg(target_os = "macos")]
        let path = "tmp/a.txt";
        let parse = |host: &str| {
            Destination::parse_with_hostname(&format!("file://{host}/{path}"), || {
                "Desk.local".into()
            })
        };
        let local = parse("").unwrap();
        assert_eq!(parse("localhost").unwrap(), local);
        assert_eq!(parse("desk.LOCAL").unwrap(), local);
        for remote in [
            "desk",
            "desk.local.example",
            "other.local",
            "user@desk.local",
        ] {
            assert!(parse(remote).is_none());
        }
        let host = crate::shell::local_hostname();
        assert!(!host.is_empty());
        assert_eq!(
            Destination::parse(&format!("file://{host}/{path}")).unwrap(),
            local
        );
    }
}
