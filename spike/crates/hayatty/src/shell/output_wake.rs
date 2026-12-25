//! ConPTY delivers small writes one by one. Queue every read immediately, but
//! let one timer shared by all tabs wake the UI for the tail of a burst.
//! On macOS a read already collects a burst. Only tabs in the background wait there.
use std::time::{Duration, Instant};

const DELAY: Duration = Duration::from_micros(400);
/// Only the header of a background tab is visible. Collect its output for a fraction of a
/// frame, so that many busy tabs together wake the UI a few hundred times a second.
const BACKGROUND: Duration = Duration::from_millis(4);
const BATCH: u8 = 8;

#[derive(Default)]
pub(super) struct Wakes {
    last: Option<Instant>,
    remaining: u8,
    echo: bool,
    prefix: Prefix,
}

impl Wakes {
    /// The next read may echo this input.
    #[cfg(any(windows, test))]
    pub(super) fn typed(&mut self) {
        self.echo = true;
    }

    /// How long this read can wait for more output. `None` wakes the UI at once.
    pub(super) fn delay(
        &mut self,
        bytes: &[u8],
        foreground: bool,
        now: Instant,
    ) -> Option<Duration> {
        // Keep track of split sequences even when something else decides.
        let seen = self.prefix.scan(bytes);
        let echo = std::mem::take(&mut self.echo);
        if !foreground {
            // A program is waiting for the answer to a query. Nothing else is urgent.
            return (!seen.query).then_some(BACKGROUND);
        }
        if self.remaining != 0
            && !(echo || seen.query || seen.unfinished || bytes.len() <= 16)
            && self.last.is_some_and(|t| now.duration_since(t) < DELAY)
        {
            self.remaining -= 1;
            return Some(DELAY);
        }
        self.last = Some(now);
        self.remaining = BATCH - 1;
        None
    }
}

struct Seen {
    /// A sequence that may ask for a reply has ended.
    query: bool,
    /// The read ended inside a sequence, or was too long to look at.
    unfinished: bool,
}

// 応答が要り得る制御列の途中かだけを覚える。パラメーターの解釈は端末側に任せる。
#[derive(Clone, Copy, Default)]
enum Prefix {
    #[default]
    Text,
    Escape,
    Csi,
    Private,
    Unknown,
}

impl Prefix {
    fn scan(&mut self, bytes: &[u8]) -> Seen {
        use Prefix::*;
        if bytes.len() > 1024 {
            // 大きな読み取りは走査しない。続きは ESC 直後と CSI の途中の両方を考慮する。
            *self = Unknown;
            return Seen {
                query: false,
                unfinished: true,
            };
        }
        let mut query = false;
        let mut rest = bytes.iter().copied();
        loop {
            let next = if matches!(self, Text) {
                rest.find(|b| matches!(b, 7 | 0x1b))
            } else {
                rest.next()
            };
            let Some(b) = next else { break };
            *self = match (*self, b) {
                (_, 0x1b) => Escape,
                (_, 7) => {
                    query = true;
                    *self
                }
                (_, 0x18 | 0x1a) => Text,
                (_, 0..=0x1f | 0x7f) => *self,
                (Text, _) => Text,
                (Escape | Unknown, b'[') => Csi,
                (Escape | Unknown, b'Z' | b'\\') => {
                    query = true;
                    Text
                }
                (Escape, _) => Text,
                (_, b'?') => Private,
                (_, 0x20..=0x3f) => *self,
                (prefix, _) => {
                    // 通常の m は色や書式の指定。?4m などの問い合わせだけを急ぐ。
                    query |= matches!(b, b'n' | b'c' | b't' | b'p' | b'u' | b'q')
                        || (b == b'm' && matches!(prefix, Private | Unknown));
                    Text
                }
            };
        }
        Seen {
            query,
            unfinished: !matches!(self, Text),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &[u8] = b"\x1b[31mabc3c0123456789\x1b[m";
    const QUERIES: [&[u8]; 13] = [
        b"\x1b[5n",
        b"\x1b[6n",
        b"\x1b[?6n",
        b"\x1b[18t",
        b"\x1b[c",
        b"\x1b[>0c",
        b"\x1b[?4m",
        b"\x1b[?2026$p",
        b"\x1b[?u",
        b"\x1b[>q",
        b"\x1bZ",
        b"\x1b]10;?\x07",
        b"\x1bP$qm\x1b\\",
    ];

    /// Whether the read wakes the UI at once, in the middle of a batch.
    fn urgent(wakes: &mut Wakes, bytes: &[u8]) -> bool {
        let now = Instant::now();
        wakes.last = Some(now);
        wakes.remaining = BATCH;
        wakes.delay(bytes, true, now).is_none()
    }

    #[test]
    fn colors_and_hexadecimal_text_are_not_queries() {
        let mut wakes = Wakes::default();
        for bytes in [
            b"\x1b[32mnormal progress\x1b[m".as_slice(),
            b"\x1b[32mnormal progress\x1b[0m",
            b"3cd0f9c2bfc03878ad3c55cacf20941a23eaaff5",
            b"c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0",
            b"abcdef1234567890 4m 0n 1t 2q 3c 4p 5u",
        ] {
            assert!(!urgent(&mut wakes, bytes), "{bytes:?}");
        }
    }

    #[test]
    fn prioritize_short_echoes_queries_and_large_reads() {
        assert!(urgent(&mut Wakes::default(), "入力".as_bytes()));
        assert!(urgent(&mut Wakes::default(), &[b'x'; 1025]));
        for query in QUERIES {
            for cut in 0..query.len() {
                for len in [0, 48, 1025] {
                    let mut wakes = Wakes::default();
                    let mut first = vec![b'x'; len];
                    first.extend_from_slice(&query[..cut]);
                    urgent(&mut wakes, &first);
                    let rest = [&query[cut..], b"some long output after"].concat();
                    assert!(urgent(&mut wakes, &rest), "{query:?} at {cut} after {len}");
                }
            }
            let mut wakes = Wakes::default();
            for b in &query[..query.len() - 1] {
                assert!(urgent(&mut wakes, std::slice::from_ref(b)));
            }
            let end = [&query[query.len() - 1..], b"some long output after"].concat();
            assert!(urgent(&mut wakes, &end));
        }
    }

    #[test]
    fn track_partial_queries_even_when_the_read_needs_an_immediate_wake() {
        let mut wakes = Wakes::default();
        assert!(urgent(&mut wakes, b"some long output first \x1b["));
        assert!(urgent(&mut wakes, b"3c and a long line of text"));
        assert!(!urgent(&mut wakes, b"3c and a long line of text"));
        assert!(urgent(&mut wakes, b"\x1b[c first query, second \x1b[?"));
        assert!(urgent(&mut wakes, b"4"));
        assert!(urgent(&mut wakes, b"m and a long line of text"));
        assert!(!urgent(&mut wakes, b"m and a long line of text"));
    }

    #[test]
    fn batch_eight_reads_but_wake_for_queries_echoes_and_pauses() {
        let mut wakes = Wakes::default();
        let start = Instant::now();
        let mut read = |bytes: &[u8], now| wakes.delay(bytes, true, now);
        for n in 0..=8 {
            let expected = (n != 0 && n != 8).then_some(DELAY);
            assert_eq!(read(LINE, start), expected, "{n}");
        }
        assert_eq!(read(b"some long output first \x1b[?", start), None);
        assert_eq!(read(b"4m some long output after", start), None);
        assert_eq!(read(b"x", start), None);
        assert_eq!(read(LINE, start), Some(DELAY));
        // The first read after a pause is shown at once.
        assert_eq!(read(LINE, start + DELAY), None);
        assert_eq!(read(LINE, start + DELAY), Some(DELAY));
        wakes.typed();
        assert_eq!(wakes.delay(LINE, true, start + DELAY), None);
        assert_eq!(wakes.delay(LINE, true, start + DELAY), Some(DELAY));
    }

    #[test]
    fn background_output_waits_together_unless_a_program_needs_a_reply() {
        let mut wakes = Wakes::default();
        let now = Instant::now();
        for bytes in [
            b"x".as_slice(),
            LINE,
            &[b'x'; 4096],
            b"\x1b[?2026h",
            b"\x1b[?",
        ] {
            assert_eq!(wakes.delay(bytes, false, now), Some(BACKGROUND));
        }
        // The rest of a query that started in the previous read.
        assert_eq!(wakes.delay(b"6n", false, now), None);
        for query in QUERIES {
            assert_eq!(wakes.delay(query, false, now), None, "{query:?}");
        }
    }
}
