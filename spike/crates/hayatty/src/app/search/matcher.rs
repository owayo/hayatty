//! Match folded text but return offsets in the original terminal cells.
use hayatty_vt::clusters::Clusters;
use std::{
    ops::Range,
    task::{Poll, ready},
    time::Instant,
};
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

fn fold_kana(ch: char, kana: bool) -> char {
    if kana && matches!(ch, 'ァ'..='ヶ' | 'ヽ' | 'ヾ') {
        char::from_u32(ch as u32 - 0x60).unwrap()
    } else {
        ch
    }
}

pub(super) fn fold(text: &str, kana: bool) -> impl Iterator<Item = char> + '_ {
    text.nfkc()
        .flat_map(char::to_lowercase)
        .map(move |ch| fold_kana(ch, kana))
}

/// The folded form of a character that its neighbours cannot change, as a scalar and how often
/// it repeats. `None` for combining marks, characters that join with one, and rare ones.
fn fold_alone(ch: char, kana: bool) -> Option<(char, usize)> {
    Some(match ch {
        _ if ch.is_ascii() => (ch.to_ascii_lowercase(), 1),
        // Kana letters and iteration marks, excluding combining and
        // compatibility characters such as ゟ and ヿ.
        'ぁ'..='ゖ' | 'ゝ'..='ゞ' | 'ァ'..='ヾ' => (fold_kana(ch, kana), 1),
        // Full-width ASCII.
        '！'..='～' => {
            let ascii = (ch as u32 - '！' as u32) as u8 + b'!';
            (char::from(ascii.to_ascii_lowercase()), 1)
        }
        '\u{3000}' => (' ', 1),
        '…' => ('.', 3),
        // Kanji, CJK punctuation and Hangul syllables.
        '\u{4e00}'..='\u{9fff}'
        | '\u{3001}'..='\u{3029}'
        | '\u{3400}'..='\u{4dbf}'
        | '\u{ac00}'..='\u{d7a3}'
        // Dashes, quotes and bullets.
        | '–'..='—'
        | '‘'..='’'
        | '“'..='”'
        | '•'
        // Arrows, technical symbols, rules, blocks, shapes, dingbats and braille.
        | '\u{2190}'..='\u{21ff}'
        | '\u{2300}'..='\u{2328}'
        | '\u{232b}'..='\u{23ff}'
        | '\u{2500}'..='\u{28ff}'
        // Emoji with their joiner and selector, and icons in the private use area.
        | '\u{1f300}'..='\u{1faff}'
        | '\u{200d}'
        | '\u{fe0f}'
        | '\u{e000}'..='\u{f8ff}' => (ch, 1),
        _ => return None,
    })
}

#[derive(Default)]
pub(super) struct Matcher {
    kana: bool,
    pattern: Vec<char>,
    fallback: Vec<usize>,
    // Bytes checked and length of the folded prefix at the last prefilter yield.
    filtered: (usize, usize),
    // Ring of source positions for the last pattern.len() folded characters.
    starts: Vec<u32>,
    offset: usize,
    matched: usize,
    resume: usize,
    // A grapheme can consume several cells, or end inside the last one.
    // Resume both iterators without walking the prefix of the line again.
    cell_cursor: (usize, u32, u32),
    found: Option<(u32, u32)>,
}

impl Matcher {
    pub fn new(query: &str, kana: bool) -> Self {
        let pattern: Vec<_> = fold(query, kana).collect();
        // Prefix lengths let overlapping matches continue without rescanning
        // a grapheme or keeping the normalized history line.
        let mut fallback = vec![0; pattern.len()];
        for i in 1..pattern.len() {
            let mut n = fallback[i - 1];
            while n > 0 && pattern[n] != pattern[i] {
                n = fallback[n - 1];
            }
            fallback[i] = n + usize::from(pattern[n] == pattern[i]);
        }
        Self {
            kana,
            starts: vec![0; pattern.len()],
            pattern,
            fallback,
            ..Self::default()
        }
    }

    pub fn pattern(&self) -> &[char] {
        &self.pattern
    }

    /// The characters which are compared with the pattern.
    pub fn folded<'t>(&self, text: &'t str) -> impl Iterator<Item = char> + 't {
        fold(text, self.kana)
    }

    pub fn reset_line(&mut self) {
        self.filtered = (0, 0);
        self.matched = 0;
        self.offset = 0;
        self.resume = 0;
        self.cell_cursor = (0, 0, 0);
        self.found = None;
    }

    pub fn extends(&self, old: &Self) -> bool {
        self.kana == old.kana && !old.pattern.is_empty() && self.pattern.starts_with(&old.pattern)
    }

    fn advance(&self, mut matched: usize, ch: char) -> usize {
        while matched > 0 && ch != self.pattern[matched] {
            matched = self.fallback[matched - 1];
        }
        matched + usize::from(ch == self.pattern[matched])
    }

    pub(super) fn may_match(&self, text: &str, ascii: bool) -> bool {
        self.filter_chunk(text, ascii, 0).is_none()
    }

    // Return the prefix length to carry into the next chunk. A possible match
    // or a scalar that cannot be folded alone requires a full cell scan.
    fn filter_chunk(&self, text: &str, ascii: bool, mut matched: usize) -> Option<usize> {
        let first = self.pattern[0];
        let mut push = |ch| {
            if matched == 0 && ch != first {
                return false;
            }
            matched = self.advance(matched, ch);
            matched == self.pattern.len()
        };
        let candidate = if ascii {
            first.is_ascii() && text.bytes().any(|b| push(b.to_ascii_lowercase() as char))
        } else {
            text.chars().any(|ch| match fold_alone(ch, self.kana) {
                Some((ch, count)) => (0..count).any(|_| push(ch)),
                None => true,
            })
        };
        (!candidate).then_some(matched)
    }

    fn prefilter(&mut self, text: &str, ascii: bool, deadline: Instant) -> Poll<bool> {
        const CHUNK: usize = 4096;
        if text.len() <= CHUNK {
            return Poll::Ready(self.may_match(text, ascii));
        }
        let (from, mut matched) = self.filtered;
        let mut rest = text.get(from..).unwrap_or_default();
        loop {
            let (chunk, tail) = rest.split_at(rest.floor_char_boundary(CHUNK));
            let Some(prefix) = self.filter_chunk(chunk, ascii, matched) else {
                return Poll::Ready(true);
            };
            if tail.is_empty() {
                return Poll::Ready(false);
            }
            if Instant::now() >= deadline {
                self.filtered = (text.len() - tail.len(), prefix);
                return Poll::Pending;
            }
            matched = prefix;
            rest = tail;
        }
    }

    fn push(&mut self, ch: char, start: u32) -> Option<u32> {
        self.starts[self.offset] = start;
        self.offset += 1;
        if self.offset == self.pattern.len() {
            self.offset = 0;
        }
        self.matched = self.advance(self.matched, ch);
        if self.matched != self.pattern.len() {
            return None;
        }
        self.matched = self.fallback[self.matched - 1];
        Some(self.starts[self.offset])
    }

    pub fn partial(&self) -> bool {
        self.filtered.0 != 0 || self.resume != 0
    }

    // Even a single wrapped line can fill many screens.
    pub fn line(
        &mut self,
        text: &str,
        ascii: bool,
        clusters: Clusters<'_>,
        starts: Range<u32>,
        previous: bool,
        deadline: Instant,
    ) -> Poll<Option<(u32, u32)>> {
        if self.pattern.is_empty() || starts.is_empty() {
            return Poll::Ready(None);
        }
        // Visit cells from the start of a candidate line, then resume only that pass.
        if self.resume == 0 && !ready!(self.prefilter(text, ascii, deadline)) {
            return Poll::Ready(None);
        }
        self.match_cells(text, ascii, clusters, starts, previous, deadline)
    }

    fn match_cells(
        &mut self,
        text: &str,
        ascii: bool,
        clusters: Clusters<'_>,
        starts: Range<u32>,
        previous: bool,
        deadline: Instant,
    ) -> Poll<Option<(u32, u32)>> {
        let from = self.resume;
        if ascii {
            for (i, &byte) in text.as_bytes().iter().enumerate().skip(from) {
                if let Some(start) = self.push(byte.to_ascii_lowercase() as char, i as u32)
                    && starts.contains(&start)
                {
                    self.found = Some((start, i as u32 + 1));
                    if !previous {
                        break;
                    }
                }
                if i % 1024 == 1023 && Instant::now() >= deadline {
                    self.resume = i + 1;
                    return Poll::Pending;
                }
            }
        } else {
            // A decomposed accent or a half-width voiced kana may span
            // multiple stored cells. Conversely a ZWJ cluster can share one.
            let (mut bytes, mut left, mut right) = self.cell_cursor;
            let mut cells = clusters.cells_from(text, bytes);
            let tail = text.get(from..).unwrap_or_default();
            for (i, (index, grapheme)) in tail.grapheme_indices(true).enumerate() {
                let start = from + index;
                let end = start + grapheme.len();
                while bytes < end {
                    let Some((cell, width)) = cells.next() else {
                        return Poll::Ready(None);
                    };
                    if bytes <= start {
                        left = right;
                    }
                    bytes += cell.len();
                    right += u32::from(width);
                }
                for ch in fold(grapheme, self.kana) {
                    if let Some(at) = self.push(ch, left)
                        && starts.contains(&at)
                    {
                        self.found = Some((at, right));
                        if !previous {
                            return Poll::Ready(self.found);
                        }
                    }
                }
                if i % 128 == 127 && Instant::now() >= deadline {
                    self.resume = end;
                    self.cell_cursor = (bytes, left, right);
                    return Poll::Pending;
                }
            }
        }
        Poll::Ready(self.found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_only_unambiguous_misses_before_visiting_cells() {
        let matcher = Matcher::new("qz", true);
        assert!(!matcher.may_match("12:00:00 [情報] 処理が完了しました。", false));
        assert!(!matcher.may_match("  └ 履歴を読み込みました", false));
        assert!(!matcher.may_match("⏺ 編集しました（３ 件）… ⎿ ✓ → ⚠\u{fe0f} 👩‍💻", false));
        assert!(!matcher.may_match("queue", true));
        assert!(matcher.may_match("abcQZ", true));
        assert!(matcher.may_match("あQzあ", false));
        for text in ["Ｑｚ", "ｶﾞ", "a\u{301}", "か\u{3099}", "ﬃ", "ゟ", "ヿ", "①"] {
            assert!(matcher.may_match(text, false), "{text}");
        }
        assert!(Matcher::new("...", true).may_match("待機中…", false));
    }

    #[test]
    fn characters_folded_alone_never_join_their_neighbours() {
        use unicode_normalization::char::{canonical_combining_class, decompose_canonical};
        let mut alone = 0;
        for ch in char::MIN..=char::MAX {
            // Every canonical composition ends with the last character of a decomposition.
            let (mut parts, mut last) = (0, ch);
            decompose_canonical(ch, |part| (parts, last) = (parts + 1, part));
            if parts > 1 {
                assert_eq!(fold_alone(last, true), None, "{last:?} joins into {ch:?}");
            }
            for kana in [false, true] {
                let Some((folded, count)) = fold_alone(ch, kana) else {
                    continue;
                };
                assert_eq!(canonical_combining_class(ch), 0, "{ch:?}");
                let expected = std::iter::repeat_n(folded, count);
                assert!(
                    fold(ch.encode_utf8(&mut [0; 4]), kana).eq(expected),
                    "{ch:?}"
                );
                alone += 1;
            }
        }
        assert!(alone > 90_000, "{alone}");
    }

    fn find(
        text: &str,
        query: &str,
        kana: bool,
        previous: bool,
        starts: Range<u32>,
        prefilter: bool,
    ) -> Option<(u32, u32)> {
        let mut matcher = Matcher::new(query, kana);
        let search = if prefilter {
            Matcher::line
        } else {
            Matcher::match_cells
        };
        // An expired deadline forces every possible yield on a wrapped line.
        for _ in 0..=text.len() {
            if let Poll::Ready(found) = search(
                &mut matcher,
                text,
                text.is_ascii(),
                Clusters::default(),
                starts.clone(),
                previous,
                Instant::now(),
            ) {
                return found;
            }
        }
        panic!("search stopped making progress");
    }

    #[test]
    fn long_misses_yield_once_per_complete_chunk_and_finish_on_the_tail() {
        for ch in ["x", "日", "🦀"] {
            let units = 4096 / ch.len();
            let text = ch.repeat(2 * units + 1);
            let mut matcher = Matcher::new("q", false);
            let step = |matcher: &mut Matcher| {
                matcher.line(
                    &text,
                    text.is_ascii(),
                    Clusters::default(),
                    0..u32::MAX,
                    true,
                    Instant::now(),
                )
            };
            for _ in 0..2 {
                assert_eq!(step(&mut matcher), Poll::Pending, "{ch}");
                assert!(matcher.partial());
            }
            assert_eq!(step(&mut matcher), Poll::Ready(None), "{ch}");
            matcher.reset_line();
            assert!(!matcher.partial());
        }
    }

    #[test]
    fn a_yield_inside_a_folded_match_preserves_the_original_cells() {
        for (word, query) in [
            ("AaAb", "aab"),
            ("AéB", "aéb"),
            ("Ｑ…ガ", "q...が"),
            ("日🦀本", "日🦀本"),
            ("👩‍💻Ａ", "👩‍💻a"),
            ("Ae\u{301}Z", "aéz"),
            ("Aか\u{3099}Z", "aガz"),
            ("AｶﾞZ", "aがz"),
        ] {
            // Put the byte limit between scalars and inside each multi-byte scalar.
            for before in 1..word.len() {
                let text = format!("{}{word}!", "-".repeat(4096 - before));
                for previous in [false, true] {
                    let search = |filter| find(&text, query, true, previous, 0..u32::MAX, filter);
                    let expected = search(false).unwrap();
                    assert_eq!(search(true), Some(expected), "{word} {before} {previous}");
                }
            }
        }
    }

    #[test]
    fn prefilter_preserves_cell_ranges_in_both_directions_and_across_yields() {
        let wrapped = format!("{}ガガガ{}ガガ", "あ".repeat(127), "ア".repeat(126));
        let long = format!("{}abc", "日本語".repeat(512));
        for text in [
            "aAaA",
            "あAaAa",
            "ＡaＡA",
            "ｶﾞガが",
            "か\u{3099}が",
            "e\u{301}É",
            "ﬃffi",
            "👩‍💻👩‍💻",
            "ゟヿ",
            "「かな・カナ」、カー。",
            "⏺ ＡＢＣ（ａｂｃ）…　→ ✓",
            "⚠\u{fe0f}👩‍💻\u{e0b0}각",
            &wrapped,
            &long,
        ] {
            for query in [
                "aa",
                "ＡＡ",
                "が",
                "ガガ",
                "é",
                "fi",
                "👩‍💻",
                "より",
                "コト",
                "カナ",
                "abc",
                "q",
                "(a",
                "...",
                ".. ",
                "→",
                "\u{fe0f}👩",
                "각",
            ] {
                for kana in [false, true] {
                    for previous in [false, true] {
                        for starts in [0..u32::MAX, 0..2, 2..u32::MAX] {
                            assert_eq!(
                                find(text, query, kana, previous, starts.clone(), true),
                                find(text, query, kana, previous, starts.clone(), false),
                                "{text:?} {query:?} {kana} {previous} {starts:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}
