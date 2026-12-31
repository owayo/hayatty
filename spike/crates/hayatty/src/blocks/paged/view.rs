//! 表示中の行と、続けてスクロールするときに使う前後の行。
//! 数行動くたびに区間を読み直さないよう、読んだ行の一部を控えておく。
use std::ops::Range;

// 前後それぞれに控える量。どちらかに達したら、それより遠い行は持たない。
const SPARE_BYTES: usize = 32 * 1024;
const SPARE_ROWS: isize = 256;

struct Row {
    // 出力の中での位置と、text の中での終わり。
    byte: usize,
    end: usize,
}

#[derive(Default)]
pub(super) struct View {
    // 控えた最初の表示行。
    first: isize,
    text: String,
    rows: Vec<Row>,
    // スクロールするまでは、表示する行だけを持つ。
    spare: bool,
}

impl View {
    // 続けて読む表示行。何も控えていなければ、表示の先頭から読む。
    pub(super) fn next(&self, offset: isize) -> isize {
        if self.rows.is_empty() {
            offset
        } else {
            self.first + self.rows.len() as isize
        }
    }

    pub(super) fn byte(&self, offset: isize) -> Option<usize> {
        let row = usize::try_from(offset - self.first).ok()?;
        self.rows.get(row).map(|row| row.byte)
    }

    pub(super) fn rows(&self, offset: isize) -> impl Iterator<Item = &str> {
        let from = usize::try_from(offset - self.first).unwrap_or(self.rows.len());
        (from..self.rows.len()).map(|i| &self.text[self.end(i)..self.end(i + 1)])
    }

    // 控えた行のうち、先頭から count 行の長さ。
    fn end(&self, count: usize) -> usize {
        count.checked_sub(1).map_or(0, |i| self.rows[i].end)
    }

    pub(super) fn clear(&mut self) {
        self.rows.clear();
        self.text.clear();
    }

    // 範囲の外の行を捨てる。残った行が offset につながらなければ、全部を読み直す。
    pub(super) fn retain(&mut self, range: Range<isize>, offset: isize) {
        let count = |row: isize| row.saturating_sub(self.first).max(0) as usize;
        let (lost, count) = (count(range.start), count(range.end).min(self.rows.len()));
        self.text.truncate(self.end(count));
        self.rows.truncate(count);
        self.drop_front(lost);
        if !(self.first..=self.next(offset)).contains(&offset) {
            self.clear();
        }
    }

    fn drop_front(&mut self, count: usize) {
        let count = count.min(self.rows.len());
        if count != 0 {
            let bytes = self.end(count);
            self.text.drain(..bytes);
            self.rows.drain(..count);
            for row in &mut self.rows {
                row.end -= bytes;
            }
            self.first += count as isize;
        }
    }

    pub(super) fn scrolled(&mut self) {
        self.spare = true;
    }

    // 読むついでに控える範囲。
    pub(super) fn wanted(&self, shown: &Range<isize>) -> Range<isize> {
        let spare = if self.spare { SPARE_ROWS } else { 0 };
        shown.start - spare..shown.end + spare
    }

    // 読んだ行を順に受け取り、表示する範囲と、その前後の行を控える。
    pub(super) fn offer(
        &mut self,
        row: isize,
        byte: usize,
        line: &str,
        shown: &Range<isize>,
        settled: bool,
    ) {
        let wanted = if settled {
            self.wanted(shown)
        } else {
            shown.clone()
        };
        if self.rows.is_empty() {
            if !(wanted.start..=shown.start).contains(&row) {
                return;
            }
            self.first = row;
        } else if row != self.next(row) {
            return;
        }
        if row >= shown.end {
            let ahead = self.text.len() - self.end((shown.end - self.first) as usize);
            if row >= wanted.end || ahead >= SPARE_BYTES {
                return;
            }
        }
        self.text.push_str(line);
        self.rows.push(Row {
            byte,
            end: self.text.len(),
        });
    }

    // 読み終えたら、表示より前の行を上限に収まる分だけ残す。
    pub(super) fn settle(&mut self, offset: isize) {
        let count = offset.saturating_sub(self.first).max(0) as usize;
        let count = count.min(self.rows.len());
        let excess = self.end(count).saturating_sub(SPARE_BYTES);
        let far = self.rows.partition_point(|row| row.end < excess) + usize::from(excess != 0);
        self.drop_front(far.max(count.saturating_sub(SPARE_ROWS as usize)));
        self.text.shrink_to_fit();
        self.rows.shrink_to_fit();
    }

    #[cfg(test)]
    pub(super) fn retained_bytes(&self) -> usize {
        self.text.capacity() + self.rows.capacity() * size_of::<Row>()
    }
}
