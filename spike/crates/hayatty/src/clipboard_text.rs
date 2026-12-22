//! Windows の CF_UNICODETEXT。UTF-8 の入力からクリップボード用の領域へ直接書く。
use std::alloc::Layout;

pub(crate) fn clipboard_layout(text: &str) -> Option<Layout> {
    // UTF-8 の先頭バイトごとに 1 単位。4 バイト文字のサロゲートペアと、
    // 単独の LF の前に挿入する CR がそれぞれもう 1 単位を使う。末尾には NUL が必要。
    // 各バイトで最大 2 単位なので、長さが isize::MAX 以下なら合計は usize に収まる。
    let mut cr = false;
    let units = text
        .bytes()
        .map(|b| {
            let extra = b >= 0xf0 || (b == b'\n' && !cr);
            cr = b == b'\r';
            usize::from(b & 0xc0 != 0x80) + usize::from(extra)
        })
        .sum::<usize>();
    Layout::array::<u16>(units + 1).ok()
}

pub(crate) fn encode_clipboard(text: &str, out: &mut [u16]) -> bool {
    fn write_units(units: impl Iterator<Item = u16>, out: &mut [u16]) -> Option<()> {
        let mut dest = out.iter_mut();
        let mut cr = false;
        for unit in units {
            if unit == u16::from(b'\n') && !cr {
                *dest.next()? = u16::from(b'\r');
            }
            cr = unit == u16::from(b'\r');
            *dest.next()? = unit;
        }
        *dest.next()? = 0;
        dest.next().is_none().then_some(())
    }
    if text.is_ascii() {
        write_units(text.bytes().map(u16::from), out).is_some()
    } else {
        write_units(text.encode_utf16(), out).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(text: &str) {
        let expected: Vec<_> = text
            .replace("\r\n", "\n")
            .replace('\n', "\r\n")
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let size = clipboard_layout(text).unwrap().size();
        assert_eq!(size, expected.len() * 2);
        let mut buffer = vec![u16::MAX; expected.len() + 1];
        let (out, guard) = buffer.split_at_mut(expected.len());
        assert!(encode_clipboard(text, out));
        assert_eq!(out, expected);
        assert_eq!(guard, &[u16::MAX]);
        assert!(!encode_clipboard(text, &mut out[1..]));
        assert!(!encode_clipboard(text, &mut buffer));
    }

    #[test]
    fn preserves_newlines_surrogates_and_the_trailing_terminator() {
        for text in ["", "abc", "\n\n", "a\r\nb\r", "日本語\ne\u{301} 👨‍👩‍👧‍👦\n"]
        {
            check(text);
        }
        check(&"0123456789\n".repeat(100_000));
        check(&"日本語 🍣\n".repeat(100_000));
    }

    #[test]
    fn clipboard_size_matches_utf16_for_every_scalar_value() {
        for start in (0..=0x10ffffu32).step_by(4096) {
            let text: String = (start..start + 4096).filter_map(char::from_u32).collect();
            check(&text);
        }
    }
}
