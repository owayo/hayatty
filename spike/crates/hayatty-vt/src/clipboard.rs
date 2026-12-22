//! OSC 52 is write-only. Decode as the PTY delivers bytes, keeping at most
//! three encoded bytes across reads. No strings are published before BEL/ST.
use crate::{Outcome, Terminal};
use base64::{Engine, engine::general_purpose::STANDARD};

const LIMIT: usize = 1024 * 1024;

#[derive(Default)]
struct Transfer {
    bytes: Vec<u8>,
    tail: [u8; 4],
    used: usize,
    padded: bool,
}

impl Transfer {
    fn decode(&mut self, block: &[u8]) -> Result<(), Outcome> {
        if self.padded {
            return Err(Outcome::Malformed);
        }
        // The last quartet can include two padding characters.
        let estimate = block.len() / 4 * 3;
        if estimate > LIMIT + 2 - self.bytes.len() {
            return Err(Outcome::Dropped);
        }
        if self.bytes.len() + estimate > self.bytes.capacity() && self.bytes.capacity() > LIMIT / 2
        {
            self.bytes.reserve_exact(LIMIT + 2 - self.bytes.len());
        }
        STANDARD
            .decode_vec(block, &mut self.bytes)
            .map_err(|_| Outcome::Malformed)?;
        self.padded = block.last() == Some(&b'=');
        if self.bytes.len() > LIMIT {
            return Err(Outcome::Dropped);
        }
        Ok(())
    }

    fn push(&mut self, mut data: &[u8]) -> Result<(), Outcome> {
        if self.used != 0 {
            let n = (4 - self.used).min(data.len());
            self.tail[self.used..self.used + n].copy_from_slice(&data[..n]);
            self.used += n;
            if self.used < 4 {
                return Ok(());
            }
            let block = self.tail;
            self.decode(&block)?;
            data = &data[n..];
        }
        let (whole, tail) = data.split_at(data.len() / 4 * 4);
        if !whole.is_empty() {
            self.decode(whole)?;
        }
        self.tail[..tail.len()].copy_from_slice(tail);
        self.used = tail.len();
        Ok(())
    }

    fn finish(self) -> Result<String, Outcome> {
        if self.used == 1 && self.tail[0] == b'?' && self.bytes.is_empty() {
            return Err(Outcome::Ignored);
        }
        if self.used != 0 || self.bytes.is_empty() || self.bytes.contains(&0) {
            return Err(Outcome::Malformed);
        }
        String::from_utf8(self.bytes).map_err(|_| Outcome::Malformed)
    }
}

#[derive(Default)]
pub(crate) struct Clipboard {
    enabled: bool,
    accepting: bool,
    transfer: Option<Result<Box<Transfer>, Outcome>>,
    ready: Option<String>,
}

impl Clipboard {
    pub fn begin(&mut self) {
        self.accepting = self.enabled;
        self.transfer = None;
    }

    pub fn cancel(&mut self) {
        self.accepting = false;
        self.transfer = None;
    }

    // Leave other OSCs in the normal 4 KiB parser. Once a header matches, only
    // its number and selector stay there, even when the body spans many reads.
    pub fn consume(&mut self, header: &mut Vec<u8>, input: &[u8]) -> bool {
        if !self.accepting {
            return false;
        }
        let mut body = input;
        if self.transfer.is_none() {
            let Some(suffix) = [b"52;c;".as_slice(), b"52;;"]
                .into_iter()
                .find_map(|prefix| {
                    let rest = prefix.strip_prefix(header.as_slice())?;
                    input.starts_with(rest).then_some(rest)
                })
            else {
                return false;
            };
            header.extend_from_slice(suffix);
            body = &input[suffix.len()..];
            self.transfer = Some(Ok(Box::default()));
        }
        if let Some(Ok(transfer)) = self.transfer.as_mut()
            && let Err(error) = transfer.push(body)
        {
            self.transfer = Some(Err(error));
        }
        true
    }

    pub fn finish(&mut self) -> Option<Outcome> {
        self.accepting = false;
        Some(
            match self.transfer.take()?.and_then(|request| request.finish()) {
                Ok(text) => {
                    self.ready = Some(text);
                    Outcome::Executed
                }
                Err(outcome) => outcome,
            },
        )
    }
}

impl Terminal {
    /// Opt in only for a trusted destination. Turning writes off also cancels
    /// partial sequences. Enabling them never resumes a previously denied one.
    pub fn set_clipboard_writes(&mut self, enabled: bool) {
        let clipboard = &mut self.pext.clipboard;
        if clipboard.enabled != enabled {
            clipboard.enabled = enabled;
            if !enabled {
                clipboard.cancel();
                clipboard.ready = None;
            }
        }
    }

    /// At most one complete write waits for the next UI event. There is no read API.
    pub fn take_clipboard_write(&mut self) -> Option<String> {
        self.pext.clipboard.ready.take()
    }

    /// A closed PTY cannot finish a partial request. Keep a completed write
    /// from the last batch available until the UI has taken it.
    pub fn cancel_clipboard_transfer(&mut self) {
        self.pext.clipboard.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn terminal() -> Terminal {
        let mut t = Terminal::new(40, 4, Default::default());
        t.set_clipboard_writes(true);
        t
    }

    #[test]
    fn every_split_and_terminator_preserves_exact_utf8_once() {
        let text = "Hello\nあ🍣\r\n";
        for header in ["52;c;", "52;;"] {
            for end in ["\x07", "\x1b\\"] {
                let sequence = format!("\x1b]{header}{}{end}", STANDARD.encode(text));
                for split in 0..sequence.len() {
                    let mut t = terminal();
                    t.feed(&sequence.as_bytes()[..split]);
                    assert!(t.take_clipboard_write().is_none());
                    t.feed(&sequence.as_bytes()[split..]);
                    assert_eq!(t.take_clipboard_write().as_deref(), Some(text));
                    assert!(t.take_clipboard_write().is_none());
                    assert!(!t.has_replies());
                }
            }
        }
    }

    #[test]
    fn invalid_denied_and_abandoned_writes_never_replace_a_complete_write() {
        for bad in [
            "c;?",
            "c;",
            "p;SGVsbG8=",
            "c;Zh==",
            "c;Zg",
            "c;Zg==Zg==",
            "c;AA==",
            "c;/w==",
            "c;Zm!v",
            "c;Zm\n9v",
            "c;Zm9v\x18",
            "c;Zm9v\x1a",
            "c;Zm9v\x1b[31m",
        ] {
            let mut t = terminal();
            t.feed(b"\x1b]52;c;SGVsbG8=\x07");
            for &byte in format!("\x1b]52;{bad}\x07").as_bytes() {
                t.feed(&[byte]);
            }
            assert_eq!(t.take_clipboard_write().as_deref(), Some("Hello"));
            assert!(!t.has_replies());
            assert!(t.pext.clipboard.transfer.is_none());
        }
        let mut t = terminal();
        t.set_clipboard_writes(false);
        t.feed(b"\x1b]52;c;SGVsbG8=\x07\x1b]52;c;SGVs");
        t.set_clipboard_writes(true);
        t.feed(b"bG8=\x07\x1b]52;c;SGVs");
        t.set_clipboard_writes(false);
        t.set_clipboard_writes(true);
        t.feed(b"bG8=\x07");
        assert!(t.take_clipboard_write().is_none());
    }

    #[test]
    fn limit_counts_decoded_bytes_and_drops_storage_after_delivery_or_overflow() {
        for n in [LIMIT, LIMIT + 1, LIMIT + 3] {
            let mut t = terminal();
            let data = STANDARD.encode(vec![b'a'; n]);
            t.feed(b"\x1b]52;c;");
            for chunk in data.as_bytes().chunks(4093) {
                t.feed(chunk);
                assert!(t.take_clipboard_write().is_none());
            }
            t.feed(b"\x07ok");
            assert_eq!(t.row_text(0), "ok");
            assert_eq!(
                t.take_clipboard_write().map(|s| s.len()),
                (n == LIMIT).then_some(n)
            );
            assert_eq!(t.counters().osc_dropped, u64::from(n > LIMIT));
            assert!(t.pext.clipboard.transfer.is_none());
        }
    }
}
