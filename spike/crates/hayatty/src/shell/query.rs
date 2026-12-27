//! A program that asks the terminal something waits for the answer. Find such output, so that
//! the UI gets it at once. A read can end anywhere, even inside a sequence.

/// What a read contained.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Seen {
    Nothing,
    /// A sequence that may ask for a reply has ended.
    Query,
    /// The read ended inside a sequence.
    Unfinished,
}

// 応答が要り得る制御列の途中かだけを覚える。頻出する ?2026h などで起こさないよう、
// 表示報告を伴う ?2033h と ?2033r だけはモード番号も区別する。
#[derive(Clone, Copy, Default)]
pub(super) enum Prefix {
    #[default]
    Text,
    Escape,
    Csi,
    Private(u16),
    Visibility,
    Unknown,
}

impl Prefix {
    pub(super) fn scan(&mut self, bytes: &[u8]) -> Seen {
        use Prefix::*;
        if bytes.len() > 1024 {
            // 大きな読み取りは走査しない。続きは ESC 直後と CSI の途中の両方を考慮する。途中で終わった
            // とみなすと、中くらいの出力をまとめられなくなる。
            *self = Unknown;
            return Seen::Nothing;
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
                (_, b'?') => Private(0),
                (Private(2033), b';') => Visibility,
                (Private(_), b';') => Private(0),
                (Private(n), b'0'..=b'9') => {
                    Private(n.saturating_mul(10).saturating_add(u16::from(b - b'0')))
                }
                (_, 0x20..=0x3f) => *self,
                (prefix, _) => {
                    // 通常の m は色や書式の指定。?4m などの問い合わせだけを急ぐ。
                    query |= matches!(b, b'n' | b'c' | b't' | b'p' | b'u' | b'q')
                        || (b == b'm' && matches!(prefix, Private(_) | Visibility | Unknown))
                        || (matches!(b, b'h' | b'r')
                            && matches!(prefix, Private(2033) | Visibility | Unknown));
                    Text
                }
            };
        }
        if query {
            Seen::Query
        } else if matches!(self, Text) {
            Seen::Nothing
        } else {
            Seen::Unfinished
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUERIES: [&[u8]; 19] = [
        b"\x1b[?998n",
        b"\x1b[?2033h",
        b"\x1b[?2033r",
        b"\x1b[?2026;2033h",
        b"\x1b[?2033;25h",
        b"\x1b[5n",
        b"\x1b[6n",
        b"\x1b[?6n",
        b"\x1b[18t",
        b"\x1b[19t",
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

    #[test]
    fn colors_and_hexadecimal_text_are_not_queries() {
        let mut prefix = Prefix::default();
        for bytes in [
            b"\x1b[32mnormal progress\x1b[m".as_slice(),
            b"\x1b[32mnormal progress\x1b[0m",
            b"3cd0f9c2bfc03878ad3c55cacf20941a23eaaff5",
            b"c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0",
            b"abcdef1234567890 4m 0n 1t 2q 3c 4p 5u",
            b"\x1b[?2026h",
            b"\x1b[?2033l",
            b"\x1b[?2033s",
            b"\x1b[?20331h",
            b"+",
        ] {
            assert_eq!(prefix.scan(bytes), Seen::Nothing, "{bytes:?}");
        }
    }

    #[test]
    fn queries_are_found_wherever_a_read_ends() {
        for query in QUERIES {
            for cut in 0..query.len() {
                for len in [0, 48, 1025] {
                    let mut prefix = Prefix::default();
                    let mut first = vec![b'x'; len];
                    first.extend_from_slice(&query[..cut]);
                    prefix.scan(&first);
                    let rest = [&query[cut..], b"some long output after"].concat();
                    let seen = prefix.scan(&rest);
                    assert_eq!(seen, Seen::Query, "{query:?} at {cut} after {len}");
                }
            }
            let mut prefix = Prefix::default();
            for b in &query[..query.len() - 1] {
                prefix.scan(std::slice::from_ref(b));
            }
            let end = [&query[query.len() - 1..], b"some long output after"].concat();
            assert_eq!(prefix.scan(&end), Seen::Query);
        }
    }
}
