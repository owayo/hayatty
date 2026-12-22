//! Match folded text but return offsets in the original terminal cells.
use hayatty_vt::clusters::Clusters;
use std::{ops::Range, task::Poll, time::Instant};
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

fn fold(text: &str, kana: bool) -> impl Iterator<Item = char> + '_ {
    text.nfkc().flat_map(char::to_lowercase).map(move |ch| {
        if kana && matches!(ch, 'ァ'..='ヶ' | 'ヽ' | 'ヾ') {
            char::from_u32(ch as u32 - 0x60).unwrap()
        } else {
            ch
        }
    })
}

#[derive(Default)]
pub(super) struct Matcher {
    kana: bool,
    pattern: Vec<char>,
    fallback: Vec<usize>,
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

    pub fn reset_line(&mut self) {
        self.matched = 0;
        self.offset = 0;
        self.resume = 0;
        self.cell_cursor = (0, 0, 0);
        self.found = None;
    }

    fn push(&mut self, ch: char, start: u32) -> Option<u32> {
        self.starts[self.offset] = start;
        self.offset += 1;
        if self.offset == self.pattern.len() {
            self.offset = 0;
        }
        while self.matched > 0 && ch != self.pattern[self.matched] {
            self.matched = self.fallback[self.matched - 1];
        }
        self.matched += usize::from(ch == self.pattern[self.matched]);
        if self.matched != self.pattern.len() {
            return None;
        }
        self.matched = self.fallback[self.matched - 1];
        Some(self.starts[self.offset])
    }

    pub fn partial(&self) -> bool {
        self.resume != 0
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
