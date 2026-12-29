//! 大きな出力は履歴の位置と区間ごとの件数だけを残す。1 回の通知で
//! 1 区間を調べる。スクロール先の再読も、未検索部分より優先して同じ枠で行う。
use super::{PagePosition, Terminal, TextPos, VecDeque, Wrap, line_content};

pub(super) const LINES: usize = 2048;
pub(super) const BYTES: usize = 256 * 1024;

struct Batch {
    text: String,
    next: Option<TextPos>,
}

impl Batch {
    fn read(term: &mut Terminal, start: TextPos, end: TextPos, limit: usize) -> Self {
        let mut text = String::new();
        let mut next = None;
        let screen = term.first_primary_line_id();
        let mut id = start.line;
        // 履歴は 1 番号につき 1 回。画面では折り返しごとに呼ばれるため、
        // 画面と直前の履歴行は末尾にまとめる。分割された論理行は途中で切らない。
        let _ = term.visit_primary_text(start, end, |newline, piece| {
            if newline {
                text.push('\n');
                let lines = (id - start.line) as usize;
                // 末尾の改行を取り除くため、最後の 2 行は同じ区間に残す。
                // 追従中は画面の手前で区切るが、1 行ずつの追記で区間を増やさない。
                let full = lines >= limit
                    || text.len() >= BYTES
                    || (id + 2 == end.line && lines + 2 >= limit);
                let tail = id + 1 == screen && (lines >= 128 || text.len() >= BYTES / 4);
                if id < screen && id + 1 < end.line && (full || tail) {
                    next = Some(TextPos { line: id, cell: 0 });
                    return None;
                }
            }
            text.push_str(piece);
            id += 1;
            Some(())
        });
        if next.is_none() && text.ends_with('\n') {
            text.pop();
        }
        Self { text, next }
    }
}

struct Page {
    start: TextPos,
    byte: usize,
    bytes: usize,
    before: isize,
    rows: usize,
    total: usize,
    matched: usize,
}

impl Page {
    fn after(&self) -> isize {
        self.before + self.rows as isize
    }
}

pub(super) struct Paged {
    pages: VecDeque<Page>,
    next: Option<TextPos>,
    end: TextPos,
    screen: u64,
    generation: u64,
    cols: usize,
    pub(super) total: usize,
    pub(super) matched: usize,
    offset: isize,
    visible: usize,
    pub(super) view: Vec<String>,
    to_end: bool,
    // 先頭の表示行の位置。幅を変えて区間を調べ直す間も同じ文字を追う。
    top: Option<usize>,
    restore: Option<usize>,
}

impl Paged {
    pub(super) fn from_buffer(
        first: TextPos,
        end: TextPos,
        cols: usize,
        visible: usize,
        position: PagePosition,
    ) -> Self {
        let mut scan = Self::new(first, end, cols, visible);
        match position {
            PagePosition::Start => {}
            PagePosition::Byte(byte) => scan.restore = Some(byte),
            PagePosition::End => scan.to_end = true,
        }
        scan
    }

    fn new(first: TextPos, end: TextPos, cols: usize, visible: usize) -> Self {
        Self {
            pages: VecDeque::new(),
            next: (first < end).then_some(first),
            end,
            screen: 0,
            generation: 0,
            cols,
            total: 0,
            matched: 0,
            offset: 0,
            visible,
            view: Vec::new(),
            to_end: false,
            top: None,
            restore: None,
        }
    }

    fn first(&self) -> isize {
        self.pages.front().map_or(0, |p| p.before)
    }

    fn last(&self) -> isize {
        self.pages.back().map_or(0, Page::after)
    }

    #[cfg(test)]
    pub(super) fn rows(&self) -> usize {
        (self.last() - self.first()) as usize
    }

    pub(super) fn screen_moved(&self, term: &Terminal) -> bool {
        !self.pages.is_empty()
            && self.next.is_none()
            && self.end.line >= self.screen
            && self.generation != term.scroll_generation()
    }

    pub(super) fn pending(&self) -> bool {
        self.next.is_some()
            || self.view.len()
                < self
                    .visible
                    .min((self.last() - self.offset).max(0) as usize)
    }

    pub(super) fn scroll(&mut self, delta: i32, visible: usize) {
        self.visible = visible;
        if delta != 0 {
            self.top = None;
            self.restore = None;
        }
        self.to_end = delta == -i32::MAX && self.next.is_some();
        let offset = (self.offset - delta as isize).clamp(
            self.first(),
            (self.last() - visible as isize).max(self.first()),
        );
        if offset != self.offset {
            self.view.clear();
            self.offset = offset;
        }
        self.view.truncate(visible);
    }

    pub(super) fn reset(&mut self, first: TextPos, cols: usize, visible: usize) {
        let anchor = self
            .restore
            .or(self.top)
            .and_then(|b| b.checked_sub(self.pages.front().map_or(0, |p| p.byte)));
        *self = Self::new(first, self.end, cols, visible);
        self.restore = anchor;
    }

    pub(super) fn restart(&mut self, first: TextPos, cols: usize) {
        *self = Self::new(first, self.end, cols, self.visible);
    }

    pub(super) fn retain(
        &mut self,
        term: &mut Terminal,
        first: TextPos,
        matches: &mut impl FnMut(&str) -> bool,
    ) {
        self.update(term, first, self.end, self.cols, matches);
    }

    // 前回、画面を含めて読んだ末尾だけは書き換わり得る。
    pub(super) fn update(
        &mut self,
        term: &mut Terminal,
        first: TextPos,
        end: TextPos,
        cols: usize,
        matches: &mut impl FnMut(&str) -> bool,
    ) {
        if cols != self.cols
            || self.next.is_some_and(|p| p < first || p >= end)
            || first >= end
            || self.pages.back().is_some_and(|p| p.start >= end)
        {
            *self = Self::new(first, end, cols, self.visible);
            return;
        }
        if self.next.is_none()
            && (self.end.line >= self.screen || self.end != end)
            && let Some(tail) = self.pages.pop_back()
        {
            self.next = Some(tail.start.max(first));
            self.total -= tail.total;
            self.matched -= tail.matched;
            self.view
                .truncate((tail.before - self.offset).max(0) as usize);
        }
        self.end = end;
        while self.pages.front().is_some_and(|p| p.start < first) {
            let old = self.pages.pop_front().unwrap();
            self.total -= old.total;
            self.matched -= old.matched;
            let stop = self.pages.front().map(|p| p.start).or(self.next);
            if first < stop.unwrap_or(self.end) {
                // 消えた区間の残りだけを再判定する。分割行の先頭を失うと
                // 除外検索では一致が増えることもある。
                let text = self.text(term, first, stop);
                let mut page = summarize(first, &text, self.cols, matches, |_, _, _| {});
                page.byte = old.byte + old.bytes.saturating_sub(page.bytes);
                page.before = old.after() - page.rows as isize;
                self.total += page.total;
                self.matched += page.matched;
                self.pages.push_front(page);
            }
            if self.offset < old.after() {
                self.view.clear();
                self.top = None;
            }
        }
        if self.pages.is_empty() {
            self.next = Some(first);
            self.offset = 0;
        } else if self.offset < self.first() {
            self.offset = self.first();
        }
    }

    // 区間末尾の改行を取り除くのは、コマンドの終端まで読んだ場合だけ。
    fn text(&self, term: &mut Terminal, start: TextPos, stop: Option<TextPos>) -> String {
        let mut text = String::new();
        super::append_primary(term, start, stop.unwrap_or(self.end), &mut text);
        if stop.is_none() && text.ends_with('\n') {
            text.pop();
        }
        text
    }

    pub(super) fn step(&mut self, term: &mut Terminal, matches: &mut impl FnMut(&str) -> bool) {
        let wanted = self.offset + self.view.len() as isize;
        if self.restore.is_none() && self.view.len() < self.visible && wanted < self.last() {
            let i = self.pages.partition_point(|p| p.after() <= wanted);
            let page = &self.pages[i];
            let stop = self.pages.get(i + 1).map(|p| p.start).or(self.next);
            let text = self.text(term, page.start, stop);
            let from = (wanted - page.before) as usize;
            let checked = summarize(page.start, &text, self.cols, matches, |row, byte, line| {
                if row >= from && self.view.len() < self.visible {
                    self.top.get_or_insert(page.byte + byte);
                    self.view.push(line.to_owned());
                }
            });
            // 終了後も画面の末尾は書き換わり得る。古い件数をもとに再読を繰り返さない。
            if checked.rows != page.rows
                || checked.matched != page.matched
                || checked.total != page.total
            {
                self.restart(
                    self.pages[0].start.max(term.history().first_pos()),
                    self.cols,
                );
            }
            return;
        }
        let Some(start) = self.next else { return };
        let limit = if self.pages.is_empty() {
            self.visible.clamp(256, LINES)
        } else {
            LINES
        };
        let batch = Batch::read(term, start, self.end, limit);
        let before = self.last();
        let base = self.pages.back().map_or(0, |p| p.byte + p.bytes);
        let mut page = summarize(start, &batch.text, self.cols, matches, |row, byte, line| {
            if let Some(anchor) = self.restore {
                if base + byte <= anchor {
                    self.offset = before + row as isize;
                }
                return;
            }
            if before + row as isize >= wanted && self.view.len() < self.visible {
                self.top.get_or_insert(base + byte);
                self.view.push(line.to_owned());
            }
        });
        if self
            .restore
            .is_some_and(|anchor| anchor < base + batch.text.len() || batch.next.is_none())
        {
            self.top = self.restore.take();
        }
        page.byte = base;
        page.before = before;
        self.total += page.total;
        self.matched += page.matched;
        self.pages.push_back(page);
        self.next = batch.next;
        self.screen = term.first_primary_line_id();
        self.generation = term.scroll_generation();
        if self.next.is_none() {
            self.scroll(if self.to_end { -i32::MAX } else { 0 }, self.visible);
        }
    }

    // 明示的な全件コピーは検索途中でも末尾まで読む。非一致行の本文を蓄積しない。
    pub(super) fn result(
        &self,
        term: &mut Terminal,
        first: TextPos,
        mut matches: impl FnMut(&str) -> bool,
    ) -> String {
        let mut result = String::new();
        let mut next = Some(first.max(term.history().first_pos()));
        let mut separator = "";
        while let Some(start) = next.filter(|p| *p < self.end) {
            let batch = Batch::read(term, start, self.end, LINES);
            for line in batch.text.lines().filter(|line| matches(line)) {
                result.push_str(separator);
                result.push_str(line);
                separator = "\n";
            }
            next = batch.next;
        }
        result
    }
}

fn summarize(
    start: TextPos,
    text: &str,
    cols: usize,
    matches: &mut impl FnMut(&str) -> bool,
    mut visit: impl FnMut(usize, usize, &str),
) -> Page {
    let mut page = Page {
        start,
        byte: 0,
        bytes: 0,
        before: 0,
        rows: 0,
        total: 0,
        matched: 0,
    };
    for raw in text.split_inclusive('\n') {
        let byte = page.bytes;
        page.bytes += raw.len();
        let line = line_content(raw);
        page.total += 1;
        if !matches(line) {
            continue;
        }
        page.matched += 1;
        if line.len() <= cols {
            visit(page.rows, byte, line);
            page.rows += 1;
        } else {
            for seg in Wrap::from_text(line, cols as u16) {
                visit(
                    page.rows,
                    byte + seg.byte_start as usize,
                    &line[seg.byte_start as usize..seg.byte_end as usize],
                );
                page.rows += 1;
            }
        }
    }
    page
}
