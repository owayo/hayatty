//! 本文を保持できる間は、履歴に確定した部分の索引を次の更新でも使う。
use super::{
    Buffered, Continuation, FilterPrefix, Output, PagePosition, Query, Range, SplitLine, Terminal,
    TextPos, VecDeque, Viewport, Wrap, line_content, paged,
};

impl FilterPrefix {
    // 検索語を変えたので確定部分を照合し直し、その手前の行までを通常の索引に渡す。
    fn reset_split(&mut self, output: &Output, query: &Query) -> usize {
        let Some(s) = &mut self.split else {
            return self.bytes;
        };
        s.search = Some(s.start);
        s.advance(output, self.bytes, query);
        s.start
    }
}

impl SplitLine {
    fn new(start: usize) -> Self {
        Self {
            start,
            search: Some(start),
        }
    }

    fn advance(&mut self, output: &Output, end: usize, query: &Query) {
        let Some(from) = self.search else { return };
        let text = output.reader()(&(from..end));
        // Σ の小文字化には前後の文脈が必要。σ・ς を探すときは、単語の途中で
        // 語末の判定を確定しない。再開位置の側にも文脈を残す。
        let sigma = !query.case && query.text.contains(['Σ', 'σ', 'ς']);
        let boundary = |ch: char| {
            ch.is_ascii_alphanumeric()
                || ch.is_ascii_whitespace()
                || matches!(ch, 'Α'..='Ρ' | 'Τ'..='Ω' | 'α'..='ω' | '一'..='鿿')
        };
        let fixed = if sigma {
            text.rfind(boundary)
                .map_or("", |i| &text[..text.ceil_char_boundary(i + 1)])
        } else {
            text
        };
        if query.text.is_empty() || query.matcher()(fixed) {
            self.search = None;
        } else {
            // 小文字化で文字数が増える İ も、元の UTF-8 のバイト数以内に収まる。
            let overlap = fixed
                .char_indices()
                .rev()
                .nth(query.text.len() - 1)
                .map_or(0, |(i, _)| i);
            self.search = Some(
                from + if sigma {
                    fixed[..overlap].rfind(boundary).unwrap_or(0)
                } else {
                    overlap
                },
            );
        }
    }
}

// 短い行は UTF-8 のバイト数を幅の上限とする。実際に折り返しを調べた行は、
// 全角や結合文字も含めて数えたセル数を、次のリサイズで再利用する。
fn wrap_line(
    breaks: &mut VecDeque<Continuation>,
    line: &str,
    index: isize,
    base: usize,
    cols: usize,
) -> usize {
    if line.len() <= cols {
        return line.len();
    }
    let mut width = 0;
    for seg in Wrap::from_text(line, cols as u16) {
        if seg.byte_start != 0 {
            breaks.push_back(Continuation {
                row: index + 1 + breaks.len() as isize,
                byte: base + seg.byte_start as usize,
            });
        }
        width = seg.cell_start as usize + usize::from(seg.cells);
    }
    width
}

// 絞り込みや幅の変更で大きく減った索引を返す。小さな変動では確保し直さない。
fn trim_index<T>(items: &mut VecDeque<T>) {
    if items.capacity() > (items.len() * 4).max(4096) {
        items.shrink_to(items.len() * 2);
    }
}

impl Buffered {
    pub(super) fn page_position(&self, previous: TextPos, first: TextPos) -> PagePosition {
        if self.offset == 0 && self.viewport.is_none() && self.anchor.is_none() {
            return PagePosition::Start;
        }
        if let Some(rows) = self.visible
            && self.anchor.is_none()
            && match self.viewport {
                Some(view) => view.ranges(self).nth(rows).is_none(),
                None => self.offset >= self.row_count().saturating_sub(rows),
            }
        {
            return PagePosition::End;
        }
        let Some(top) = self
            .anchor
            .or_else(|| self.visible_ranges().next().map(|r| r.start))
        else {
            return PagePosition::Start;
        };
        // 区間検索のバイト位置は、残っている出力の先頭が 0 になる。
        // 分割された論理行には、履歴の番号が変わっても改行が入らない。
        let head = if first > previous {
            match self.splits.binary_search_by_key(&first.line, |&(id, _)| id) {
                Ok(i) => self.splits[i].1,
                Err(n) => self
                    .output
                    .skip_lines((first.line - previous.line) as usize - n),
            }
        } else {
            self.output.head
        };
        if top > head {
            PagePosition::Byte(top - head)
        } else {
            PagePosition::Start
        }
    }

    // 上限を超えたら None を返す。呼び出し側が作成途中の索引ごと区間検索に切り替える。
    pub(super) fn try_refresh(
        &mut self,
        term: &mut Terminal,
        previous: TextPos,
        range: Range<TextPos>,
        live: bool,
        cols: usize,
        query: &Query,
    ) -> Option<()> {
        let Range { start: first, end } = range;
        if end.line.saturating_sub(first.line) > paged::LINES as u64 {
            return None;
        }
        // 出力を更新する時だけ、確定済みの行と末尾を同じ幅の索引に戻す。
        if let Some(view) = self.viewport.take() {
            self.rebuild_wrapping(cols);
            self.offset = self.row_at(view.top);
        }
        let screen = term.first_screen_line_id();
        let (mut start, top) = self.restore_prefix(previous, first, end, screen, cols, query);

        // 終了したコマンドの出力がすべて履歴に移ったら、最後まで控える。それまでは最後の履歴行から
        // 読み直す。出力末尾の改行を除いても、この境界は変わらない。
        let complete = end.line < screen;
        let next = if complete {
            end
        } else {
            TextPos {
                line: screen.saturating_sub(1),
                cell: 0,
            }
        };
        if next > start && !term.alternate_screen() {
            self.commit_history(term, start..next, complete, live, cols, query)?;
            start = next;
        }
        if start < end {
            self.read_tail(term, start, end, live, cols, query)?;
        }
        if let Some(byte) = top.filter(|&byte| byte >= self.output.head) {
            self.offset = self.row_at(byte);
        }
        // 進捗表示でカーソルが上下しても、先頭の行が残っている間は動かさない。
        // 履歴の消去などで先頭が範囲外になったときだけ、最終ページを埋める。
        let rows = self.row_count();
        if self.offset >= rows {
            let visible = self.visible.unwrap_or_else(|| term.rows()).max(1);
            self.offset = rows.saturating_sub(visible);
        }
        Some(())
    }

    fn restore_prefix(
        &mut self,
        previous: TextPos,
        first: TextPos,
        end: TextPos,
        screen: u64,
        cols: usize,
        query: &Query,
    ) -> (TextPos, Option<usize>) {
        let mut start = first;
        let mut top = None;
        if let Some(mut p) = self.prefix.take()
            && previous <= first
            && first.line < p.next.line
            && p.next.line <= screen
            && p.next <= end
            && p.complete == (p.next == end)
        {
            start = p.next;
            if first > previous && p.split.is_some() {
                // 長い行の先頭が消えると折り返し位置もずれる。表示中の文字を覚えておく。
                top = self.visible_ranges().next().map(|r| r.start);
            }
            self.output.truncate(p.bytes);
            self.lines.truncate(p.matched);
            self.breaks.truncate(p.breaks);
            self.width_bound = p.width_bound;
            self.total = p.total;
            self.anchor = self.anchor.filter(|&byte| byte < p.bytes);
            if first > previous {
                self.prune(
                    first.line - previous.line,
                    first.line,
                    cols,
                    &mut p.split,
                    query,
                );
            }
            self.remember(start, p.complete, p.split);
        } else {
            self.output = Output::default();
            self.splits.clear();
            self.clear_matches();
        }
        (start, top)
    }

    fn commit_history(
        &mut self,
        term: &mut Terminal,
        range: Range<TextPos>,
        complete: bool,
        live: bool,
        cols: usize,
        query: &Query,
    ) -> Option<()> {
        let Range { start, end: next } = range;
        let from = self.output.end();
        let mut split = self.prefix.as_ref().and_then(|p| p.split);
        let line_start = split.map_or(from, |s| s.start);
        let last = self.append_history(term, start, next, line_start, live)?;
        if complete {
            self.output.trim_newline();
        }
        // 履歴へ移った区間の末尾が論理行の途中なら、件数と表示の判定は
        // 画面の続きと合わせて行う。すでに確定した折り返しはそのまま残す。
        let continues = !complete && self.splits.back().is_some_and(|&(id, _)| id == next.line);
        let through = if continues { last } else { self.output.end() };
        if through > from || !continues {
            self.index(from..through, cols, split.take(), query);
        }
        if continues {
            split.get_or_insert_with(|| SplitLine::new(last)).advance(
                &self.output,
                self.output.end(),
                query,
            );
        }
        self.remember(next, complete, split);
        Some(())
    }

    fn read_tail(
        &mut self,
        term: &mut Terminal,
        start: TextPos,
        end: TextPos,
        live: bool,
        cols: usize,
        query: &Query,
    ) -> Option<()> {
        let from = self.output.end();
        let remaining = paged::BYTES.saturating_sub(from - self.output.head);
        // 改行のない出力の追従中は、すでに照合した長い行の先頭を読み直さない。
        let split = live
            && self
                .prefix
                .as_ref()
                .and_then(|p| p.split)
                .is_some_and(|s| s.start == self.output.head);
        let budget = if split { paged::BYTES } else { remaining };
        let mut tail = term
            .extract_text_bounded(start, end, budget, paged::LINES)
            .filter(|text| text.len() <= remaining || !text.contains('\n'))?;
        if tail.ends_with('\n') {
            tail.pop();
        }
        self.output.append_tail(tail);
        self.index_tail(from, cols, query);
        Some(())
    }

    // 履歴は長い論理行を複数の番号に分けて格納する。絞り込みでは改行を
    // 加えずにつなぐため、分割位置だけ番号とバイト位置を控える。
    fn append_history(
        &mut self,
        term: &mut Terminal,
        start: TextPos,
        next: TextPos,
        mut last: usize,
        live: bool,
    ) -> Option<usize> {
        let mut id = start.line;
        term.visit_text(start, next, |newline, text| {
            if (!live || newline || last != self.output.head)
                && self.output.end() - self.output.head + text.len() + usize::from(newline)
                    > paged::BYTES
            {
                return None;
            }
            if newline {
                self.output.append("\n");
                last = self.output.end();
            } else if id > start.line {
                self.splits.push_back((id, self.output.end()));
            }
            self.output.append(text);
            id += 1;
            Some(())
        })?;
        Some(last)
    }

    fn prune(
        &mut self,
        lost: u64,
        first: u64,
        cols: usize,
        split: &mut Option<SplitLine>,
        query: &Query,
    ) {
        let mut complete = lost as usize;
        let mut partial = None;
        while let Some(&(id, byte)) = self.splits.front() {
            if id > first {
                break;
            }
            self.splits.pop_front();
            complete -= 1;
            if id == first {
                partial = Some(byte);
            }
        }
        // 先頭が論理行の途中なら、古い一致判定をその行の分まで取り除く。
        let after = self
            .output
            .skip_lines(complete + usize::from(partial.is_some()));
        let head = partial.unwrap_or(after);
        let lines = self.lines.partition_point(|l| l.start < after);
        let breaks = self.breaks.partition_point(|b| b.byte < after);
        self.lines.drain(..lines);
        self.breaks.drain(..breaks);
        self.row_base += (lines + breaks) as isize;
        self.total -= complete;
        self.output.discard_before(head);
        self.anchor = self.anchor.filter(|&byte| byte >= head);
        let remaining = self.offset.checked_sub(lines + breaks);
        let retained_rows = self.row_count();

        // 除外検索では、行の先頭が消えたために初めて一致することもある。
        if let Some(start) = partial {
            if let Some(s) = split
                && start >= s.start
            {
                // 画面まで続く行なら、残った先頭から照合し直し、続きと一緒に表示する。
                *s = SplitLine::new(start);
                s.advance(&self.output, self.output.end(), query);
                self.offset = 0;
                return;
            }
            let raw = (self.output.reader())(&(start..after));
            let line = line_content(raw);
            if query.predicate()(line) {
                let mut wraps = VecDeque::new();
                let width = wrap_line(&mut wraps, line, 0, start, cols);
                self.width_bound = self.width_bound.max(width);
                self.row_base -= (1 + wraps.len()) as isize;
                self.lines.push_front(start..start + line.len());
                for mut b in wraps.into_iter().rev() {
                    b.row += self.row_base;
                    self.breaks.push_front(b);
                }
            }
        }
        self.offset = remaining.map_or(0, |r| r + (self.row_count() - retained_rows));
    }
    fn remember(&mut self, next: TextPos, complete: bool, split: Option<SplitLine>) {
        self.prefix = Some(FilterPrefix {
            next,
            complete,
            bytes: self.output.end(),
            breaks: self.breaks.len(),
            width_bound: self.width_bound,
            total: self.total,
            matched: self.lines.len(),
            split,
        });
    }

    pub(super) fn row_count(&self) -> usize {
        if let Some(view) = self.viewport {
            let mut read = self.output.reader();
            return self.lines.iter().map(|line| view.count(read(line))).sum();
        }
        self.lines.len() + self.breaks.len()
    }
    pub(super) fn visible_ranges(&self) -> impl Iterator<Item = Range<usize>> {
        // 先頭だけ二分探索し、後は表示行に合わせて折り返し位置をたどる。
        let mut next = self
            .breaks
            .partition_point(|b| b.row < self.row_base + self.offset as isize);
        let end = if self.viewport.is_some() {
            0
        } else {
            self.row_count()
        };
        let indexed = (self.offset..end).map(move |row| {
            let start = self
                .breaks
                .get(next)
                .filter(|b| b.row == self.row_base + row as isize);
            next += usize::from(start.is_some());
            let end = self
                .breaks
                .get(next)
                .filter(|b| b.row == self.row_base + row as isize + 1);
            let line = &self.lines[row - next];
            start.map_or(line.start, |b| b.byte)..end.map_or(line.end, |b| b.byte)
        });
        indexed.chain(self.viewport.into_iter().flat_map(|v| v.ranges(self)))
    }
    pub(super) fn visible_rows(&self) -> impl Iterator<Item = &str> {
        let mut read = self.output.reader();
        self.visible_ranges().map(move |r| read(&r))
    }

    pub(super) fn result(&self) -> String {
        let size =
            self.lines.iter().map(Range::len).sum::<usize>() + self.lines.len().saturating_sub(1);
        let mut text = String::with_capacity(size);
        let mut read = self.output.reader();
        for (i, line) in self.lines.iter().enumerate() {
            if i != 0 {
                text.push('\n');
            }
            text.push_str(read(line));
        }
        text
    }
    pub(super) fn scroll_by(&mut self, lines: i32, visible: usize) {
        self.visible = Some(visible);
        self.anchor = None;
        if let Some(mut view) = self.viewport {
            view.scroll(self, lines, visible);
            self.viewport = Some(view);
            return;
        }
        self.offset = self
            .offset
            .saturating_add_signed(-(lines as isize))
            .min(self.row_count().saturating_sub(visible));
    }
    pub(super) fn keep_position(&mut self) {
        if self.anchor.is_none() {
            let first = self.visible_ranges().next();
            self.anchor = first.map(|r| r.start);
        }
    }
    pub(super) fn fit(&mut self, visible: usize) {
        self.visible = Some(visible);
        if let Some(mut view) = self.viewport {
            if let Some(anchor) = self.anchor {
                view.align(self, anchor);
            }
            let requested = view.top;
            view.fit(self, visible);
            if view.top != requested {
                self.anchor.get_or_insert(requested);
            }
            self.viewport = Some(view);
            return;
        }
        let last = self.row_count().saturating_sub(visible);
        if self.offset > last {
            self.keep_position();
        }
        if let Some(byte) = self.anchor {
            self.offset = self.row_at(byte).min(last);
        }
    }
    fn row_at(&self, byte: usize) -> usize {
        let line = self
            .lines
            .partition_point(|l| l.start <= byte)
            .saturating_sub(1);
        let extra = self.breaks.partition_point(|b| b.byte <= byte);
        line + extra
    }
    pub(super) fn reflow(&mut self, cols: usize, visible: usize) {
        self.keep_position();
        // 画面から離れた一致行まで幅変更のたびに走査しない。
        // すべて収まるときは従来どおり、論理行の番号だけで移動できる。
        if self.lines.len() > visible.max(1024) && self.width_bound > cols {
            self.breaks.clear();
            trim_index(&mut self.breaks);
            self.viewport = Some(Viewport {
                cols: cols as u16,
                top: self.lines[0].start,
            });
        } else {
            self.rebuild_wrapping(cols);
        }
        self.fit(visible);
    }
    pub(super) fn rebuild_wrapping(&mut self, cols: usize) {
        self.viewport = None;
        self.breaks.clear();
        self.row_base = 0;
        if self.width_bound > cols {
            let mut bound = 0;
            let mut read = self.output.reader();
            for (i, line) in self.lines.iter().enumerate() {
                let width = wrap_line(&mut self.breaks, read(line), i as isize, line.start, cols);
                bound = bound.max(width);
            }
            self.width_bound = self.width_bound.min(bound);
        }
        if let Some(p) = &mut self.prefix {
            p.breaks = self.breaks.partition_point(|b| b.byte < p.bytes);
            p.width_bound = p.width_bound.min(self.width_bound);
        }
        trim_index(&mut self.breaks);
    }

    pub(super) fn narrow(&mut self, query: &Query, cols: usize) {
        self.offset = 0;
        self.anchor = None;
        {
            let mut matches = query.predicate();
            let mut read = self.output.reader();
            self.lines.retain(|range| matches(read(range)));
        }
        trim_index(&mut self.lines);
        if let Some(p) = &mut self.prefix {
            let end = p.reset_split(&self.output, query);
            p.matched = self.lines.partition_point(|line| line.start < end);
        }
        self.rebuild_wrapping(cols);
    }

    pub(super) fn apply(&mut self, query: &Query, cols: usize) {
        self.offset = 0;
        self.clear_matches();
        let mut start = self.output.head;
        if let Some(mut p) = self.prefix.take() {
            start = p.bytes;
            let end = p.reset_split(&self.output, query);
            self.index(self.output.head..end, cols, None, query);
            p.breaks = self.breaks.len();
            p.width_bound = self.width_bound;
            p.total = self.total;
            p.matched = self.lines.len();
            self.prefix = Some(p);
        }
        self.index_tail(start, cols, query);
        trim_index(&mut self.lines);
        trim_index(&mut self.breaks);
    }
    fn clear_matches(&mut self) {
        self.viewport = None;
        self.total = 0;
        self.anchor = None;
        self.lines.clear();
        self.breaks.clear();
        self.row_base = 0;
        self.width_bound = 0;
    }
    fn index_tail(&mut self, from: usize, cols: usize, query: &Query) {
        let split = self.prefix.as_ref().and_then(|p| p.split);
        self.index(from..self.output.end(), cols, split, query);
        if let Some(p) = &mut self.prefix
            && split.is_some()
        {
            p.breaks = self.breaks.partition_point(|b| b.byte < p.bytes);
        }
    }

    // 境界をまたぐ行だけ先に処理する。改行は追記部分だけから探し、折り返しは
    // 最後の表示行から再開する。全角文字が入り切らない場合や結合文字にも対応する。
    fn index_split(
        &mut self,
        split: SplitLine,
        bytes: Range<usize>,
        cols: usize,
        query: &Query,
    ) -> usize {
        let suffix = self.output.parts(bytes.clone()).next().unwrap_or_default();
        let len = suffix.find('\n').map_or(suffix.len(), |n| n + 1);
        let end = bytes.start + len;
        let raw = self.output.reader()(&(split.start..end));
        let line = line_content(raw);
        self.total += 1;
        let keep = query.includes(|| {
            split
                .search
                .is_none_or(|from| query.matcher()(&line[from - split.start..]))
        });
        if !keep {
            self.breaks
                .truncate(self.breaks.partition_point(|b| b.byte < split.start));
        } else {
            let base = self
                .breaks
                .back()
                .map_or(split.start, |b| b.byte.max(split.start));
            let width = wrap_line(
                &mut self.breaks,
                &line[base - split.start..],
                self.row_base + self.lines.len() as isize,
                base,
                cols,
            );
            self.width_bound = self.width_bound.max(base - split.start + width);
            self.lines.push_back(split.start..split.start + line.len());
        }
        end
    }

    fn index(
        &mut self,
        mut bytes: Range<usize>,
        cols: usize,
        split: Option<SplitLine>,
        query: &Query,
    ) {
        if let Some(split) = split {
            bytes.start = self.index_split(split, bytes.clone(), cols, query);
        }
        if bytes.is_empty() {
            return;
        }
        let mut matches = query.predicate();
        let mut next = bytes.start;
        for raw in self
            .output
            .parts(bytes)
            .flat_map(|part| part.split_inclusive('\n'))
        {
            let base = next;
            next += raw.len();
            let line = line_content(raw);
            self.total += 1;
            if !matches(line) {
                continue;
            }
            let width = wrap_line(
                &mut self.breaks,
                line,
                self.row_base + self.lines.len() as isize,
                base,
                cols,
            );
            self.width_bound = self.width_bound.max(width);
            self.lines.push_back(base..base + line.len());
        }
    }
}
