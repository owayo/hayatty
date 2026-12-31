//! 改行のない長い出力の索引。履歴を読み直す位置と、確定した表示行の数を控える。
use super::{PrefixSearch, Query, Terminal, TextPos, Wrap};
use std::ops::Range;

struct Chunk {
    start: TextPos,
    byte: usize,
    // この区間で折り返しを再開した表示行。前の区間から続く場合は byte より前。
    from: usize,
    row: usize,
}

pub(super) struct LongLine {
    pub(super) start: TextPos,
    pub(super) end: TextPos,
    chunks: Vec<Chunk>,
    bytes: usize,
    rows: usize,
    search: PrefixSearch,
    pub(super) included: bool,
    // 未確定の表示行だけは、次の区間と一緒に折り返す。
    pub(super) tail: String,
}

impl LongLine {
    pub(super) fn new(start: TextPos, query: &Query) -> Self {
        Self {
            start,
            end: start,
            chunks: Vec::new(),
            bytes: 0,
            rows: 0,
            search: PrefixSearch::new(query),
            included: false,
            tail: String::new(),
        }
    }

    pub(super) fn stable_bytes(&self) -> usize {
        self.bytes - self.tail.len()
    }

    pub(super) fn stable_rows(&self) -> usize {
        if self.included { self.rows } else { 0 }
    }

    fn read(&self, term: &mut Terminal, range: Range<usize>) -> String {
        let i = self.chunks.partition_point(|c| c.byte <= range.start) - 1;
        let chunk = &self.chunks[i];
        let mut byte = chunk.byte;
        let mut text = String::with_capacity(range.len());
        let _ = term.visit_primary_text(chunk.start, self.end, |_, piece| {
            let from = range.start.saturating_sub(byte);
            let to = (range.end - byte).min(piece.len());
            if from < to {
                text.push_str(&piece[from..to]);
            }
            byte += piece.len();
            (byte < range.end).then_some(())
        });
        text
    }

    pub(super) fn push(&mut self, next: TextPos, text: &str, query: &Query, cols: usize) {
        self.search.push(query, text);
        self.chunks.push(Chunk {
            start: self.end,
            byte: self.bytes,
            from: self.stable_bytes(),
            row: self.rows,
        });
        self.bytes += text.len();
        self.end = next;
        let mut joined = std::mem::take(&mut self.tail);
        joined.push_str(text);
        for seg in Wrap::from_text(&joined, cols as u16) {
            if seg.wraps {
                self.rows += 1;
            } else {
                self.tail.push_str(&joined[seg.byte_start as usize..]);
            }
        }
    }

    pub(super) fn matches(&self, query: &Query, line: &str) -> bool {
        self.search.includes(query, line)
    }

    // 走査の途中でも、除外検索でなければ一致した時点で結果に含めると分かる。
    pub(super) fn expected(&self, query: &Query) -> bool {
        self.included || (!query.exclude && self.search.found())
    }

    #[cfg(test)]
    pub(super) fn retained_text_bytes(&self) -> usize {
        self.tail.capacity() + self.search.retained_bytes()
    }

    // スクロール先または幅変更前の文字が属する区間だけを読み直す。
    pub(super) fn visit(
        &self,
        term: &mut Terminal,
        cols: usize,
        mut through: impl FnMut(usize, usize) -> bool,
        mut visit: impl FnMut(usize, usize, &str),
    ) {
        let i = self.chunks.partition_point(|c| through(c.row, c.from)) - 1;
        let chunk = &self.chunks[i];
        let end = self
            .chunks
            .get(i + 1)
            .map_or(self.stable_bytes(), |c| c.from);
        let text = self.read(term, chunk.from..end);
        for (row, seg) in Wrap::from_text(&text, cols as u16).enumerate() {
            let start = seg.byte_start as usize;
            visit(
                chunk.row + row,
                chunk.from + start,
                &text[start..seg.byte_end as usize],
            );
        }
    }
}
