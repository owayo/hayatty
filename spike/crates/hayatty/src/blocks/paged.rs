//! 大きな出力は履歴の位置と区間ごとの件数だけを残す。1 回の通知で
//! 1 区間を調べる。スクロール先の再読も、未検索部分より優先して同じ枠で行う。
use super::{
    PagePosition, Query, Terminal, TextPos, VecDeque, Wrap, line_content, query::PrefixSearch,
};
mod long_line;
use long_line::LongLine;

pub(super) const LINES: usize = 2048;
pub(super) const BYTES: usize = 256 * 1024;

struct Batch {
    text: String,
    next: Option<TextPos>,
    continues: bool,
}

impl Batch {
    fn read(term: &mut Terminal, start: TextPos, end: TextPos, limit: usize) -> Self {
        let mut text = String::new();
        let mut next = None;
        let screen = term.first_primary_line_id();
        let mut id = start.line;
        let mut line = start;
        let mut line_byte = 0;
        let mut continues = false;
        // 履歴は 1 番号につき 1 回。画面では折り返しごとに呼ばれるため、
        // 画面と直前の履歴行は末尾にまとめる。
        let _ = term.visit_primary_text(start, end, |newline, piece| {
            if newline {
                text.push('\n');
                line = TextPos { line: id, cell: 0 };
                line_byte = text.len();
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
            } else if id < screen && id < end.line {
                // 追記のたびに読み直す末尾は、初回の走査より短く区切る。
                let bytes = text.len() - line_byte;
                if bytes >= BYTES / 2 || (id + 1 == screen && bytes >= BYTES / 4) {
                    // 長い行の手前に別の行があれば、そこまでを通常の区間にする。
                    // 長い行そのものは、履歴に確定した部分だけを途中で分ける。
                    if line_byte != 0 {
                        text.truncate(line_byte);
                        next = Some(line);
                    } else {
                        next = Some(TextPos { line: id, cell: 0 });
                        continues = true;
                    }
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
        Self {
            text,
            next,
            continues,
        }
    }
}

struct Page {
    start: TextPos,
    long: Option<Box<LongLine>>,
    byte: usize,
    bytes: usize,
    before: isize,
    rows: usize,
    total: usize,
    matched: usize,
}

impl Page {
    fn resume(&self) -> TextPos {
        self.long.as_ref().map_or(self.start, |line| line.end)
    }

    fn after(&self) -> isize {
        self.before + self.rows as isize
    }
}

pub(super) struct Paged {
    pages: VecDeque<Page>,
    // まだ改行や画面に到達していない論理行。確定したら末尾の区間に引き渡す。
    open: Option<Box<LongLine>>,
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
            open: None,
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

    #[cfg(test)]
    pub(super) fn retained_text_bytes(&self) -> usize {
        self.pages
            .iter()
            .filter_map(|page| page.long.as_ref())
            .chain(self.open.iter())
            .map(|line| line.retained_text_bytes())
            .chain(self.view.iter().map(String::capacity))
            .sum()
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

    pub(super) fn retain(&mut self, term: &mut Terminal, first: TextPos, query: &Query) {
        self.update(term, first, self.end, self.cols, query);
    }

    // 前回、画面を含めて読んだ末尾だけは書き換わり得る。
    pub(super) fn update(
        &mut self,
        term: &mut Terminal,
        first: TextPos,
        end: TextPos,
        cols: usize,
        query: &Query,
    ) {
        if cols != self.cols
            || self.next.is_some_and(|p| p < first || p >= end)
            || first >= end
            || self.pages.back().is_some_and(|p| p.resume() >= end)
            || self.open.as_ref().is_some_and(|line| line.start < first)
        {
            *self = Self::new(first, end, cols, self.visible);
            return;
        }
        if self.next.is_none()
            && (self.end.line >= self.screen || self.end != end)
            && let Some(tail) = self.pages.pop_back()
        {
            self.next = Some(tail.resume().max(first));
            self.total -= tail.total;
            self.matched -= tail.matched;
            self.open = tail.long;
            let stable = self.open.as_ref().map_or(0, |line| line.stable_rows());
            self.view
                .truncate((tail.before + stable as isize - self.offset).max(0) as usize);
            if self.open.as_ref().is_some_and(|line| line.start < first) {
                self.open = None;
                self.next = Some(first);
                self.view.clear();
                self.top = None;
            }
        }
        self.end = end;
        while self.pages.front().is_some_and(|p| p.start < first) {
            let old = self.pages.pop_front().unwrap();
            self.total -= old.total;
            self.matched -= old.matched;
            let stop = self.pages.front().map(|p| p.start).or(self.pending_start());
            if first < stop.unwrap_or(self.end) {
                if old.long.is_some() {
                    // 長い行の先頭が消えた場合、残った部分を区間単位で照合し直す。
                    *self = Self::new(first, end, cols, self.visible);
                    return;
                }
                // 消えた区間の残りだけを再判定する。分割行の先頭を失うと
                // 除外検索では一致が増えることもある。
                let text = self.text(term, first, stop);
                let mut page = summarize(first, &text, self.cols, None, query, |_, _, _| {});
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
        if self.pages.is_empty() && self.open.is_none() {
            self.next = Some(first);
            self.offset = 0;
        } else if self.offset < self.first() {
            self.offset = self.first();
        }
    }

    fn pending_start(&self) -> Option<TextPos> {
        self.open.as_ref().map(|line| line.start).or(self.next)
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

    pub(super) fn step(&mut self, term: &mut Terminal, query: &Query) {
        let wanted = self.offset + self.view.len() as isize;
        if self.restore.is_none() && self.view.len() < self.visible && wanted < self.last() {
            let i = self.pages.partition_point(|p| p.after() <= wanted);
            let page = &self.pages[i];
            let from = (wanted - page.before) as usize;
            let prefix = page.long.as_ref().filter(|line| from < line.stable_rows());
            let mut text = if prefix.is_some() {
                String::new()
            } else {
                let stop = self
                    .pages
                    .get(i + 1)
                    .map(|p| p.start)
                    .or(self.pending_start());
                self.text(term, page.resume(), stop)
            };
            let visit = |row: usize, byte: usize, line: &str| {
                if row >= from && self.view.len() < self.visible {
                    self.top.get_or_insert(page.byte + byte);
                    self.view.push(line.to_owned());
                }
            };
            if let Some(line) = prefix {
                line.visit(term, self.cols, |row, _| row <= from, visit);
                return;
            }
            if let Some(line) = &page.long {
                text.insert_str(0, &line.tail);
            }
            let checked = summarize(
                page.start,
                &text,
                self.cols,
                page.long.as_deref(),
                query,
                visit,
            );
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
        let mut batch = Batch::read(term, start, self.end, limit);
        if batch.continues {
            let next = batch.next.unwrap();
            self.open
                .get_or_insert_with(|| Box::new(LongLine::new(start, query)))
                .push(next, &batch.text, query, self.cols);
            self.next = Some(next);
            return;
        }
        let before = self.last();
        let base = self.pages.back().map_or(0, |p| p.byte + p.bytes);
        let mut long = self.open.take();
        if let Some(line) = &mut long {
            line.included = line.matches(query, batch.text.lines().next().unwrap_or_default());
            if !line.included {
                self.view.truncate((before - self.offset).max(0) as usize);
                if self.offset >= before {
                    self.top = None;
                }
            } else if let Some(anchor) = self.restore
                && (base..base + line.stable_bytes()).contains(&anchor)
            {
                line.visit(
                    term,
                    self.cols,
                    |_, byte| base + byte <= anchor,
                    |row, byte, _| {
                        if base + byte <= anchor {
                            self.offset = before + row as isize;
                        }
                    },
                );
            }
            batch.text.insert_str(0, &line.tail);
        }
        let mut page = summarize(
            start,
            &batch.text,
            self.cols,
            long.as_deref(),
            query,
            |row, byte, line| {
                if let Some(anchor) = self.restore {
                    if base + byte <= anchor {
                        self.offset = before + row as isize;
                    }
                    return;
                }
                // 一致した長い行の先頭は、次の通知で該当区間から取り出す。
                if before + row as isize == self.offset + self.view.len() as isize
                    && self.view.len() < self.visible
                {
                    self.top.get_or_insert(base + byte);
                    self.view.push(line.to_owned());
                }
            },
        );
        if self
            .restore
            .is_some_and(|anchor| anchor < base + page.bytes || batch.next.is_none())
        {
            self.top = self.restore.take();
        }
        page.byte = base;
        page.before = before;
        page.long = long;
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
    pub(super) fn result(&self, term: &mut Terminal, first: TextPos, query: &Query) -> String {
        let mut result = String::new();
        let first = first.max(term.history().first_pos());
        if first >= self.end {
            return result;
        }
        if query.text.is_empty() {
            super::append_primary(term, first, self.end, &mut result);
            if result.ends_with('\n') {
                result.pop();
            }
            return result;
        }
        let mut next = Some(first);
        let mut separator = "";
        let mut matches = query.predicate();
        let mut long = None;
        while let Some(start) = next.filter(|p| *p < self.end) {
            let batch = Batch::read(term, start, self.end, LINES);
            next = batch.next;
            if batch.continues {
                let (_, search) = long.get_or_insert_with(|| (start, PrefixSearch::new(query)));
                search.push(query, &batch.text);
                continue;
            }
            let mut lines = batch.text.lines();
            if let Some((begin, search)) = long.take() {
                let line = lines.next().unwrap_or_default();
                if search.includes(query, line) {
                    result.push_str(separator);
                    super::append_primary(term, begin, start, &mut result);
                    result.push_str(line);
                    separator = "\n";
                }
            }
            for line in lines.filter(|line| matches(line)) {
                result.push_str(separator);
                result.push_str(line);
                separator = "\n";
            }
        }
        result
    }
}

fn summarize(
    start: TextPos,
    text: &str,
    cols: usize,
    long: Option<&LongLine>,
    query: &Query,
    mut visit: impl FnMut(usize, usize, &str),
) -> Page {
    let mut matches = query.predicate();
    let mut page = Page {
        start: long.map_or(start, |line| line.start),
        long: None,
        byte: 0,
        bytes: long.map_or(0, LongLine::stable_bytes),
        before: 0,
        rows: long.map_or(0, LongLine::stable_rows),
        total: 0,
        matched: 0,
    };
    for raw in text.split_inclusive('\n') {
        let byte = page.bytes;
        page.bytes += raw.len();
        let line = line_content(raw);
        page.total += 1;
        let included = if let Some(prefix) = long.filter(|_| page.total == 1) {
            prefix.included
        } else {
            matches(line)
        };
        if !included {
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
