//! 確定した出力は論理行の境目で分ける。先頭を捨てても、残りの行のバイト位置は変わらない。
use std::{collections::VecDeque, ops::Range};

const CHUNK: usize = 64 * 1024;

struct Chunk {
    start: usize,
    text: String,
}

#[derive(Default)]
pub(super) struct Output {
    chunks: VecDeque<Chunk>,
    pub(super) head: usize,
}

impl Output {
    pub(super) fn end(&self) -> usize {
        self.chunks
            .back()
            .map_or(self.head, |b| b.start + b.text.len())
    }

    pub(super) fn append(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self
            .chunks
            .back()
            .is_none_or(|b| b.text.len() + text.len() >= CHUNK && b.text.ends_with('\n'))
        {
            // 2 個目からは区間の大きさで確保し、少しずつ伸ばしたときの余りを残さない。
            let capacity = if self.chunks.is_empty() { 0 } else { CHUNK };
            self.chunks.push_back(Chunk {
                start: self.end(),
                text: String::with_capacity(capacity),
            });
        }
        self.chunks.back_mut().unwrap().text.push_str(text);
    }

    // 書き換わる末尾は次回まとめて捨てる。終了済みの出力も複製せずに受け取る。
    pub(super) fn append_tail(&mut self, text: String) {
        // 分割位置をまたぐ論理行は、表示・コピーのどちらも 1 つの文字列から読む。
        if self.chunks.back().is_some_and(|b| !b.text.ends_with('\n')) {
            self.append(&text);
            return;
        }
        if !text.is_empty() {
            self.chunks.push_back(Chunk {
                start: self.end(),
                text,
            });
        }
    }

    pub(super) fn trim_newline(&mut self) {
        if self.chunks.back().is_some_and(|b| b.text.ends_with('\n')) {
            self.truncate(self.end() - 1);
        }
    }

    pub(super) fn truncate(&mut self, end: usize) {
        while self.chunks.back().is_some_and(|b| b.start >= end) {
            self.chunks.pop_back();
        }
        if let Some(b) = self.chunks.back_mut() {
            b.text.truncate(end - b.start);
        }
    }

    pub(super) fn discard_before(&mut self, start: usize) {
        self.head = start;
        while self
            .chunks
            .front()
            .is_some_and(|b| b.start + b.text.len() <= start)
        {
            self.chunks.pop_front();
        }
        // 1 行を伸ばしながら履歴の先頭を捨てるときも、古い本文を保持し続けない。
        if let Some(b) = self.chunks.front_mut() {
            let lost = start - b.start;
            if lost >= CHUNK && lost >= b.text.len() / 2 {
                b.text.drain(..lost);
                b.start = start;
                b.text.shrink_to((b.text.len() * 2).max(CHUNK));
            }
        }
    }

    fn chunk_at(&self, byte: usize) -> usize {
        self.chunks
            .partition_point(|b| b.start <= byte)
            .saturating_sub(1)
    }

    /// 指定範囲を行の途中で切らずに順に読む。
    pub(super) fn parts(&self, range: Range<usize>) -> impl Iterator<Item = &str> {
        let first = self.chunk_at(range.start);
        self.chunks
            .range(first..)
            .take_while(move |b| b.start < range.end)
            .map(move |b| {
                let from = range.start.saturating_sub(b.start);
                &b.text[from..b.text.len().min(range.end - b.start)]
            })
    }

    /// 先頭から順に読む場合は直前の区間を再利用する。離れた行へは二分探索で移る。
    pub(super) fn reader<'a>(&'a self) -> impl FnMut(&Range<usize>) -> &'a str {
        let mut i = 0;
        move |r| {
            if r.is_empty() {
                return "";
            }
            let b = &self.chunks[i];
            if r.start < b.start || r.start >= b.start + b.text.len() {
                i = self.chunk_at(r.start);
            }
            let b = &self.chunks[i];
            &b.text[r.start - b.start..r.end - b.start]
        }
    }

    /// 失われた論理行だけを読み飛ばし、残る行の先頭を求める。
    pub(super) fn skip_lines(&self, mut count: usize) -> usize {
        let mut from = self.head;
        if count != 0 {
            for part in self.parts(self.head..self.end()) {
                for (i, _) in part.match_indices('\n') {
                    count -= 1;
                    if count == 0 {
                        return from + i + 1;
                    }
                }
                from += part.len();
            }
        }
        from
    }
}
