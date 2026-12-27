use hayatty_vt::{CommandBlock, Terminal, TextPos, wrap::Wrap};
use std::{collections::VecDeque, ops::Range};
mod output;
mod paged;
mod viewport;
use output::Output;
use viewport::Viewport;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    Command,
    Output,
    Both,
    Prompt,
    Directory,
}

pub fn extract(term: &mut Terminal, block: &CommandBlock, part: Part) -> String {
    let end = block.end.unwrap_or_else(|| term.cursor_position());
    let (mut start, end) = match part {
        Part::Command => (block.input, block.output),
        Part::Output => (block.output, end),
        Part::Both => (block.input, end),
        Part::Prompt => (block.prompt, block.input),
        Part::Directory => return block.cwd.clone(),
    };
    let mut text = String::new();
    // コマンドの行には、右側のプロンプトや続きの印も混ざっている。先頭の行が履歴から消えた後は、
    // ほかのコマンドと同じように、残っている行だけを取り出す。
    if let (Part::Command | Part::Both, Some(command)) = (part, &block.command)
        && start >= term.history().first_pos()
    {
        text = format!("{command}\n");
        start = block.output;
    }
    let _ = term.visit_text(start, end, |newline, piece| {
        if newline {
            text.push('\n');
        }
        text.push_str(piece);
        Some(())
    });
    if text.ends_with('\n') {
        text.pop();
    }
    text
}

/// Read just the prompt suffix for this block. Never copy a username or path implicitly.
pub fn with_prompt(term: &mut Terminal, block: &CommandBlock, part: Part, shell: &str) -> String {
    let mut text = extract(term, block, part);
    // The command is not part of the text if its position is unknown or it left the history.
    if text.is_empty() || block.input == block.output || block.input < term.history().first_pos() {
        return text;
    }
    let prompt = extract(term, block, Part::Prompt);
    let symbol = match prompt.trim_end().chars().next_back() {
        Some(c @ ('>' | '$' | '%' | '#')) => c,
        _ if matches!(shell, "PowerShell" | "pwsh" | "cmd") => '>',
        _ => '$',
    };
    text.insert_str(0, &format!("{symbol} "));
    text
}

// 画面上の行は CR やカーソル移動で書き換わる。履歴に確定した部分だけ再利用する。
struct FilterPrefix {
    next: TextPos,
    // 終了したコマンドの出力を最後まで含む。もう変わらないので、読み直さない。
    complete: bool,
    bytes: usize,
    breaks: usize,
    width_bound: usize,
    total: usize,
    matched: usize,
    split: Option<SplitLine>,
}

impl FilterPrefix {
    // 検索語を変えたので確定部分を照合し直し、その手前の行までを通常の索引に渡す。
    fn reset_split(&mut self, output: &Output, query: &str, case: bool) -> usize {
        let Some(s) = &mut self.split else {
            return self.bytes;
        };
        s.search = Some(s.start);
        s.advance(output, self.bytes, query, case);
        s.start
    }
}

// 履歴との境界をまたぐ 1 行。本文は Output にある。確定部分だけで一致すれば
// search は None。それ以外は次に照合を始める位置を、検索語の長さだけ戻しておく。
#[derive(Clone, Copy)]
struct SplitLine {
    start: usize,
    search: Option<usize>,
}

impl SplitLine {
    fn new(start: usize) -> Self {
        Self {
            start,
            search: Some(start),
        }
    }

    fn advance(&mut self, output: &Output, end: usize, query: &str, case: bool) {
        let Some(from) = self.search else { return };
        let text = output.reader()(&(from..end));
        // Σ の小文字化には前後の文脈が必要。σ・ς を探すときは、単語の途中で
        // 語末の判定を確定しない。再開位置の側にも文脈を残す。
        let sigma = !case && query.contains(['Σ', 'σ', 'ς']);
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
        if query.is_empty() || line_matcher(query, case)(fixed) {
            self.search = None;
        } else {
            // 小文字化で文字数が増える İ も、元の UTF-8 のバイト数以内に収まる。
            let overlap = fixed
                .char_indices()
                .rev()
                .nth(query.len() - 1)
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

// 折り返しの続きが始まる表示行と、元の出力でのバイト位置。
struct Continuation {
    row: isize,
    byte: usize,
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
    for seg in Wrap::new(line, line.is_ascii(), cols as u16) {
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

// 小文字に変換しても変わらず、別の文字の小文字化でも現れない範囲に限る。
fn case_invariant(ch: char) -> bool {
    match ch {
        '\u{3040}'..='\u{30ff}' | '\u{4e00}'..='\u{9fff}' => true,
        _ => ch.is_ascii() && !ch.is_ascii_alphabetic(),
    }
}

struct LowercaseQuery {
    text: String,
    ascii: bool,
    fold_ascii_only: bool,
    scratch: String,
}

impl LowercaseQuery {
    fn from_query(query: &str) -> Self {
        let text = query.to_lowercase();
        Self {
            ascii: text.is_ascii(),
            fold_ascii_only: text.chars().all(|ch| ch.is_ascii() || case_invariant(ch)),
            text,
            scratch: String::new(),
        }
    }

    #[inline]
    fn matches_line(&mut self, line: &str) -> bool {
        let ascii = line.is_ascii();
        if ascii && !self.ascii {
            return false;
        }
        let scratch = &mut self.scratch;
        scratch.clear();
        // 非 ASCII から ASCII が生じるのは K → k と İ → i + 結合点だけ。
        if ascii || (self.fold_ascii_only && !line.contains('K') && !line.contains('İ')) {
            if let [letter] = self.text.as_bytes() {
                return line.as_bytes().contains(letter)
                    || line.as_bytes().contains(&letter.to_ascii_uppercase());
            }
            scratch.push_str(line);
            scratch.make_ascii_lowercase();
        } else if line.contains('Σ') {
            // 語末かどうかで小文字が変わる。
            return line.to_lowercase().contains(&self.text);
        } else {
            for ch in line.chars() {
                if ch.is_ascii() {
                    scratch.push(ch.to_ascii_lowercase());
                } else if case_invariant(ch) {
                    scratch.push(ch);
                } else {
                    scratch.extend(ch.to_lowercase());
                }
            }
        }
        scratch.contains(&self.text)
    }
}

fn line_matcher(query: &str, case: bool) -> impl FnMut(&str) -> bool + '_ {
    let literal = case || query.chars().all(case_invariant);
    let mut lower = (!literal).then(|| LowercaseQuery::from_query(query));
    move |line| match &mut lower {
        Some(folded) => folded.matches_line(line),
        None => line.contains(query),
    }
}

fn line_content(raw: &str) -> &str {
    raw.strip_suffix('\n')
        .map_or(raw, |s| s.strip_suffix('\r').unwrap_or(s))
}

pub struct Filter {
    pub block: TextPos,
    pub command: String,
    pub query: String,
    pub case: bool,
    pub exclude: bool,
    // 読み出した範囲の先頭。履歴がここより先まで消えたら、その分を取り除く。
    first: TextPos,
    offset: usize,
    viewport: Option<Viewport>,
    anchor: Option<usize>,
    pub total: usize,
    // 検索は論理行単位。幅を変えるときは一致した行の折り返しだけを作り直す。
    lines: VecDeque<Range<usize>>,
    breaks: VecDeque<Continuation>,
    // 先頭を捨てるたびに、残った折り返し位置を全件書き換えずに済むようにする。
    row_base: isize,
    splits: VecDeque<(u64, usize)>,
    width_bound: usize,
    output: Output,
    prefix: Option<FilterPrefix>,
    paged: Option<paged::Paged>,
    pub pending: bool,
}
impl Filter {
    pub fn new(term: &mut Terminal, b: &CommandBlock, case: bool, cols: usize) -> Self {
        let mut f = Self {
            block: b.prompt,
            command: extract(term, b, Part::Command),
            query: String::new(),
            case,
            exclude: false,
            first: b.output,
            offset: 0,
            viewport: None,
            anchor: None,
            total: 0,
            lines: VecDeque::new(),
            breaks: VecDeque::new(),
            row_base: 0,
            splits: VecDeque::new(),
            width_bound: 0,
            output: Output::default(),
            prefix: None,
            paged: None,
            pending: false,
        };
        f.refresh(term, b, cols);
        f
    }
    /// 読み出した行が、履歴から消えたか。それより前の行だけが消えても、結果は変わらない。
    pub fn expired(&self, term: &Terminal) -> bool {
        (self.total > 0 || self.scanning()) && self.first < term.history().first_pos()
            || self.paged.as_ref().is_some_and(|p| p.screen_moved(term))
    }

    /// コマンドの記録が無くなったら、最後に把握した終端より先は追わない。
    pub fn detach(&mut self, term: &mut Terminal) {
        self.pending = false;
        if let Some(scan) = &mut self.paged {
            // コマンド一覧から外れても範囲は固定し、残存する履歴だけを参照する。
            self.first = self.first.max(term.history().first_pos());
            scan.retain(
                term,
                self.first,
                &mut paged::predicate(&self.query, self.case, self.exclude),
            );
            self.total = scan.total;
        } else {
            self.first.line = u64::MAX;
        }
    }

    pub fn refresh(&mut self, term: &mut Terminal, b: &CommandBlock, cols: usize) {
        self.pending = false;
        // 出力を更新する時だけ、確定済みの行と末尾を同じ幅の索引に戻す。
        if let Some(view) = self.viewport.take() {
            self.rebuild_wrapping(cols);
            self.offset = self.row_at(view.top);
        }
        let first = b.output.max(term.history().first_pos());
        let end = b.end.unwrap_or_else(|| term.cursor_position());
        if let Some(scan) = &mut self.paged {
            self.first = first;
            scan.update(
                term,
                first,
                end,
                cols,
                &mut paged::predicate(&self.query, self.case, self.exclude),
            );
            self.total = scan.total;
            return;
        }
        if end.line.saturating_sub(first.line) > paged::LINES as u64 {
            self.start_scan(term, first, end, cols);
            return;
        }
        let screen = term.first_screen_line_id();
        let mut start = first;
        let mut top = None;
        if let Some(mut p) = self.prefix.take()
            && self.first <= first
            && first.line < p.next.line
            && p.next.line <= screen
            && p.next <= end
            && p.complete == (p.next == end)
        {
            start = p.next;
            if first > self.first && p.split.is_some() {
                // 長い行の先頭が消えると折り返し位置もずれる。表示中の文字を覚えておく。
                top = self.visible_ranges().next().map(|r| r.start);
            }
            self.output.truncate(p.bytes);
            self.lines.truncate(p.matched);
            self.breaks.truncate(p.breaks);
            self.width_bound = p.width_bound;
            self.total = p.total;
            self.anchor = self.anchor.filter(|&byte| byte < p.bytes);
            if first > self.first {
                self.prune(first.line - self.first.line, first.line, cols, &mut p.split);
            }
            self.remember(start, p.complete, p.split);
        } else {
            self.output = Output::default();
            self.splits.clear();
            self.clear_matches();
        }
        self.first = first;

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
            let from = self.output.end();
            let mut split = self.prefix.as_ref().and_then(|p| p.split);
            let line_start = split.map_or(from, |s| s.start);
            let Some(last) = self.append_history(term, start, next, line_start, b.end.is_none())
            else {
                self.start_scan(term, first, end, cols);
                return;
            };
            if complete {
                self.output.trim_newline();
            }
            // 履歴へ移った区間の末尾が論理行の途中なら、件数と表示の判定は
            // 画面の続きと合わせて行う。すでに確定した折り返しはそのまま残す。
            let continues = !complete && self.splits.back().is_some_and(|&(id, _)| id == next.line);
            let through = if continues { last } else { self.output.end() };
            if through > from || !continues {
                self.index(from..through, cols, split.take());
            }
            if continues {
                split.get_or_insert_with(|| SplitLine::new(last)).advance(
                    &self.output,
                    self.output.end(),
                    &self.query,
                    self.case,
                );
            }
            self.remember(next, complete, split);
            start = next;
        }
        if start < end {
            let from = self.output.end();
            let remaining = paged::BYTES.saturating_sub(from - self.output.head);
            // 改行のない出力の追従中は、すでに照合した長い行の先頭を読み直さない。
            let split = b.end.is_none()
                && self
                    .prefix
                    .as_ref()
                    .and_then(|p| p.split)
                    .is_some_and(|s| s.start == self.output.head);
            let budget = if split { paged::BYTES } else { remaining };
            let Some(mut tail) = term
                .extract_text_bounded(start, end, budget, paged::LINES)
                .filter(|text| text.len() <= remaining || !text.contains('\n'))
            else {
                self.start_scan(term, first, end, cols);
                return;
            };
            if tail.ends_with('\n') {
                tail.pop();
            }
            self.output.append_tail(tail);
            self.index_tail(from, cols);
        }
        if let Some(byte) = top.filter(|&byte| byte >= self.output.head) {
            self.offset = self.row_at(byte);
        }
        self.offset = self.offset.min(self.row_count().saturating_sub(1));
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

    fn start_scan(&mut self, term: &mut Terminal, first: TextPos, end: TextPos, cols: usize) {
        self.first = first;
        self.prefix = None;
        self.clear_matches();
        self.output = Output::default();
        self.splits = VecDeque::new();
        self.lines = VecDeque::new();
        self.breaks = VecDeque::new();
        self.paged = Some(paged::Paged::new(first, end, cols, term.rows()));
        self.step(term);
    }

    pub fn scanning(&self) -> bool {
        self.paged.as_ref().is_some_and(paged::Paged::pending)
    }

    pub fn step(&mut self, term: &mut Terminal) {
        if let Some(scan) = &mut self.paged {
            scan.step(
                term,
                &mut paged::predicate(&self.query, self.case, self.exclude),
            );
            self.total = scan.total;
        }
    }

    pub fn hide(&mut self) {
        if let Some(scan) = &mut self.paged {
            scan.view = Vec::new();
        }
    }

    pub fn copy_result(&self, term: &mut Terminal) -> String {
        if let Some(scan) = &self.paged {
            scan.result(
                term,
                self.first,
                paged::predicate(&self.query, self.case, self.exclude),
            )
        } else {
            self.result()
        }
    }

    fn prune(&mut self, lost: u64, first: u64, cols: usize, split: &mut Option<SplitLine>) {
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
                s.advance(&self.output, self.output.end(), &self.query, self.case);
                self.offset = 0;
                return;
            }
            let raw = (self.output.reader())(&(start..after));
            let line = line_content(raw);
            if self.query.is_empty() || line_matcher(&self.query, self.case)(line) != self.exclude {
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
            matched: self.matched(),
            split,
        });
    }
    pub fn matched(&self) -> usize {
        self.paged.as_ref().map_or(self.lines.len(), |p| p.matched)
    }
    pub fn row_count(&self) -> usize {
        if let Some(scan) = &self.paged {
            return scan.rows();
        }
        if let Some(view) = self.viewport {
            let mut read = self.output.reader();
            return self.lines.iter().map(|line| view.count(read(line))).sum();
        }
        self.lines.len() + self.breaks.len()
    }
    fn visible_ranges(&self) -> impl Iterator<Item = Range<usize>> {
        // 先頭だけ二分探索し、後は表示行に合わせて折り返し位置をたどる。
        let mut next = self
            .breaks
            .partition_point(|b| b.row < self.row_base + self.offset as isize);
        let end = if self.paged.is_some() || self.viewport.is_some() {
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
    pub fn visible_rows(&self, count: usize) -> impl Iterator<Item = &str> {
        let mut read = self.output.reader();
        let page = self
            .paged
            .iter()
            .flat_map(|p| p.view.iter().map(String::as_str));
        page.chain(self.visible_ranges().map(move |r| read(&r)))
            .take(count)
    }
    // CR で同じ行の文字だけ変わることがある。画面外の履歴は読み出さない。
    pub(crate) fn visible_key(&self, count: usize) -> (usize, usize, u64) {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        self.scanning().hash(&mut hash);
        for row in self.visible_rows(count) {
            row.hash(&mut hash);
        }
        (self.total, self.matched(), hash.finish())
    }
    // 本文が手元にある小さい出力専用。UI からの全件コピーは copy_result を使う。
    pub fn result(&self) -> String {
        debug_assert!(self.paged.is_none());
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
    pub fn scroll_by(&mut self, lines: i32, visible: usize) {
        if let Some(scan) = &mut self.paged {
            scan.scroll(lines, visible);
            return;
        }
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
    fn keep_position(&mut self) {
        if self.anchor.is_none() {
            let first = self.visible_ranges().next();
            self.anchor = first.map(|r| r.start);
        }
    }
    pub fn fit(&mut self, visible: usize) {
        if let Some(scan) = &mut self.paged {
            scan.scroll(0, visible);
            return;
        }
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
    pub fn reflow(&mut self, cols: usize, visible: usize) {
        if let Some(scan) = &mut self.paged {
            scan.reset(self.first, cols, visible);
            self.total = 0;
            return;
        }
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
    fn rebuild_wrapping(&mut self, cols: usize) {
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

    pub fn extend_query(&mut self, text: &str, cols: usize) {
        let before = self.query.len();
        self.query.extend(
            text.chars()
                .filter(|c| !c.is_control())
                .take(512usize.saturating_sub(self.query.chars().count())),
        );
        if self.query.len() == before {
            return;
        }
        // 除外中は、いったん消えた行も追記で再び表示される。
        // 大文字小文字を無視する検索では、語末の Σ などが追記で別の小文字になる。
        let previous = &self.query[..before];
        if self.paged.is_some()
            || self.exclude
            || before == 0
            || self.matched() == self.total
            || (!self.case
                && !previous.is_ascii()
                && !previous.chars().all(case_invariant)
                && !self
                    .query
                    .to_lowercase()
                    .starts_with(&previous.to_lowercase()))
        {
            self.apply(cols);
            return;
        }
        self.offset = 0;
        self.anchor = None;
        {
            let mut matches = line_matcher(&self.query, self.case);
            let mut read = self.output.reader();
            self.lines.retain(|range| matches(read(range)));
        }
        trim_index(&mut self.lines);
        if let Some(p) = &mut self.prefix {
            let end = p.reset_split(&self.output, &self.query, self.case);
            p.matched = self.lines.partition_point(|line| line.start < end);
        }
        self.rebuild_wrapping(cols);
    }
    pub fn apply(&mut self, cols: usize) {
        if let Some(scan) = &mut self.paged {
            scan.restart(self.first, cols);
            self.total = 0;
            return;
        }
        self.offset = 0;
        self.clear_matches();
        let mut start = self.output.head;
        if let Some(mut p) = self.prefix.take() {
            start = p.bytes;
            let end = p.reset_split(&self.output, &self.query, self.case);
            self.index(self.output.head..end, cols, None);
            p.breaks = self.breaks.len();
            p.width_bound = self.width_bound;
            p.total = self.total;
            p.matched = self.matched();
            self.prefix = Some(p);
        }
        self.index_tail(start, cols);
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
    fn index_tail(&mut self, from: usize, cols: usize) {
        let split = self.prefix.as_ref().and_then(|p| p.split);
        self.index(from..self.output.end(), cols, split);
        if let Some(p) = &mut self.prefix
            && split.is_some()
        {
            p.breaks = self.breaks.partition_point(|b| b.byte < p.bytes);
        }
    }

    // 境界をまたぐ行だけ先に処理する。改行は追記部分だけから探し、折り返しは
    // 最後の表示行から再開する。全角文字が入り切らない場合や結合文字にも対応する。
    fn index_split(&mut self, split: SplitLine, bytes: Range<usize>, cols: usize) -> usize {
        let suffix = self.output.parts(bytes.clone()).next().unwrap_or_default();
        let len = suffix.find('\n').map_or(suffix.len(), |n| n + 1);
        let end = bytes.start + len;
        let raw = self.output.reader()(&(split.start..end));
        let line = line_content(raw);
        self.total += 1;
        let found = split
            .search
            .is_none_or(|from| line_matcher(&self.query, self.case)(&line[from - split.start..]));
        if !self.query.is_empty() && found == self.exclude {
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

    fn index(&mut self, mut bytes: Range<usize>, cols: usize, split: Option<SplitLine>) {
        if let Some(split) = split {
            bytes.start = self.index_split(split, bytes.clone(), cols);
        }
        if bytes.is_empty() {
            return;
        }
        let mut matches = line_matcher(&self.query, self.case);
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
            if !self.query.is_empty() && matches(line) == self.exclude {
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
#[cfg(test)]
mod tests {
    use super::*;
    mod split;
    fn output(f: &Filter) -> String {
        f.output.parts(f.output.head..f.output.end()).collect()
    }

    #[test]
    fn live_split_line_switches_to_pages_after_a_line_break() {
        let mut t = Terminal::new(120, 8, Default::default());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
        let b = t.commands()[0].clone();
        t.feed(&vec![b'x'; paged::BYTES + 40_000]);
        let mut f = Filter::new(&mut t, &b, false, 120);
        assert!(f.paged.is_none() && f.prefix.as_ref().unwrap().split.is_some());
        t.feed(b"\r\nneedle\r\n");
        f.refresh(&mut t, &b, 120);
        assert!(f.paged.is_some() && output(&f).is_empty());
        f.extend_query("needle", 120);
        finish_scan(&mut f, &mut t);
        assert_eq!((f.total, f.matched()), (2, 1));
        assert_eq!(f.copy_result(&mut t), "needle");
    }

    #[test]
    fn large_filter_shows_the_first_rows_before_reading_the_whole_history() {
        check_large_filter(10_000);
    }

    #[test]
    #[ignore = "large synthetic history"]
    fn large_filter_keeps_the_same_limits_at_half_a_million_lines() {
        check_large_filter(100_000);
        check_large_filter(500_000);
    }

    fn check_large_filter(count: usize) {
        let mut t = Terminal::new(120, 40, Default::default());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
        let line = "X".repeat(100);
        let data = format!("{line}\r\n").repeat(1000);
        for _ in 0..count / 1000 {
            t.feed(data.as_bytes());
        }
        t.feed(b"\x1b]133;D;0\x07");
        let block = t.commands().back().unwrap().clone();
        t.feed(&b"\r\n".repeat(45));
        let before = t.history().stats().unpacked;
        let mut f = Filter::new(&mut t, &block, false, 120);
        assert!(
            f.visible_rows(40)
                .eq(std::iter::repeat_n(line.as_str(), 40))
        );
        assert!(t.history().stats().unpacked - before <= 8);
        assert!(f.total <= 256 && f.scanning());
        if count == 10_000 {
            assert_eq!(f.copy_result(&mut t), extract(&mut t, &block, Part::Output));
        }
        finish_scan(&mut f, &mut t);
        assert_eq!((f.matched(), f.total), (count, count));
        assert!(output(&f).is_empty());
        assert_eq!(f.paged.as_ref().unwrap().view.len(), 40);
        f.extend_query("z", 120);
        finish_scan(&mut f, &mut t);
        assert_eq!((f.matched(), f.total), (0, count));
        assert!(f.paged.as_ref().unwrap().view.is_empty());
    }

    fn finish_scan(f: &mut Filter, t: &mut Terminal) {
        for _ in 0..1000 {
            if !f.scanning() {
                return;
            }
            let before = f.total;
            f.step(t);
            assert!(f.total - before <= paged::LINES);
        }
        panic!("filter did not settle");
    }

    #[test]
    fn large_filter_limits_bytes_and_joins_split_history_before_matching() {
        let mut t = Terminal::new(120, 8, Default::default());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
        let line = "X".repeat(1200);
        t.feed(format!("{line}\r\n").repeat(230).as_bytes());
        let split = format!("head{}tail", "あ".repeat(20_000));
        t.feed(format!("{split}\r\n\r\nend\r\n\x1b]133;D;0\x07").as_bytes());
        let block = t.commands()[0].clone();
        t.feed(&b"\r\n".repeat(20));
        let mut f = Filter::new(&mut t, &block, false, 120);
        assert!(f.scanning() && f.total < 230 && output(&f).is_empty());
        f.extend_query("tail", 120);
        assert_eq!(f.copy_result(&mut t), split);
        finish_scan(&mut f, &mut t);
        assert_eq!((f.total, f.matched()), (233, 1));
        f.exclude = true;
        f.apply(120);
        finish_scan(&mut f, &mut t);
        assert_eq!(
            f.copy_result(&mut t),
            format!("{line}\n").repeat(230) + "\nend"
        );
    }

    #[test]
    fn large_filter_scrolls_across_pages_and_reflows_at_the_same_character() {
        let mut t = Terminal::new(48, 10, Default::default());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
        for i in 0..5000 {
            t.feed(format!("{i:04}abcd日本語\r\n").as_bytes());
        }
        t.feed(b"\x1b]133;D;0\x07");
        let b = t.commands()[0].clone();
        let mut f = Filter::new(&mut t, &b, false, 8);
        finish_scan(&mut f, &mut t);
        f.scroll_by(-511, 3);
        finish_scan(&mut f, &mut t);
        assert_eq!(
            f.visible_rows(3).collect::<Vec<_>>(),
            ["日本語", "0256abcd", "日本語"]
        );
        f.reflow(32, 3);
        finish_scan(&mut f, &mut t);
        assert_eq!(f.visible_rows(1).next(), Some("0255abcd日本語"));
        f.reflow(8, 3);
        finish_scan(&mut f, &mut t);
        assert_eq!(f.visible_rows(1).next(), Some("日本語"));
        f.extend_query("999", 8);
        f.scroll_by(-i32::MAX, 2);
        finish_scan(&mut f, &mut t);
        assert_eq!(
            f.visible_rows(2).collect::<Vec<_>>(),
            ["4999abcd", "日本語"]
        );
    }

    #[test]
    fn large_filter_drops_the_visible_head_even_in_its_last_page() {
        let mut t = Terminal::new(
            48,
            10,
            hayatty_vt::HistoryConfig {
                block_bytes: 1024,
                ..Default::default()
            },
        );
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
        for i in 0..3000 {
            t.feed(format!("{i:04}\r\n").as_bytes());
        }
        t.feed(b"\x1b]133;D;0\x07");
        let b = t.commands()[0].clone();
        t.feed(&b"\r\n".repeat(20));
        let mut f = Filter::new(&mut t, &b, false, 48);
        finish_scan(&mut f, &mut t);
        f.scroll_by(-2350, 3);
        finish_scan(&mut f, &mut t);
        assert_eq!(f.visible_rows(1).next(), Some("2350"));
        while t.history().first_id() < b.output.line + 2400 {
            t.history_mut().discard_oldest_block();
        }
        f.refresh(&mut t, &b, 48);
        finish_scan(&mut f, &mut t);
        let raw = extract(&mut t, &b, Part::Output);
        assert!(f.visible_rows(3).eq(raw.lines().take(3)));
        assert_eq!(f.total, raw.lines().count());
    }

    #[test]
    fn large_filter_replaces_partial_results_and_tracks_the_live_range() {
        let mut t = Terminal::new(48, 10, Default::default());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
        let running = t.commands()[0].clone();
        let mut f = Filter::new(&mut t, &running, false, 48);
        for i in 0..4200 {
            t.feed(format!("{i:05} 日本語の ERROR 行\r\n\r\nok\r\n").as_bytes());
        }
        f.refresh(&mut t, &running, 48);
        assert!(f.scanning());
        f.extend_query("err", 48);
        f.step(&mut t);
        f.extend_query("or", 48);
        f.exclude = true;
        f.apply(48);
        t.feed(b"progress\rupdated");
        f.refresh(&mut t, &running, 48);
        // 実行中の出力の終端は現在のカーソル。書き残した末尾の s は含まない。
        let expected = "\nok\n".repeat(4200) + "updated";
        assert_eq!(f.copy_result(&mut t), expected);
        finish_scan(&mut f, &mut t);
        assert_eq!((f.total, f.matched()), (12601, 8401));
        t.feed(b"\r\x1b[Kerror\r\nlast\x1b]133;D;0\x07unrelated");
        let b = t.commands()[0].clone();
        f.refresh(&mut t, &b, 48);
        finish_scan(&mut f, &mut t);
        assert_eq!(f.copy_result(&mut t), "\nok\n".repeat(4200) + "last");
        f.scroll_by(-i32::MAX, 3);
        finish_scan(&mut f, &mut t);
        assert_eq!(f.visible_rows(3).collect::<Vec<_>>(), ["", "ok", "last"]);
        f.hide();
        assert_eq!(f.visible_rows(3).count(), 0);
        finish_scan(&mut f, &mut t);
        assert_eq!(f.visible_rows(3).last(), Some("last"));
        f.case = true;
        f.apply(48);
        f.step(&mut t);
        t.history_mut().discard_oldest_block();
        f.refresh(&mut t, &b, 48);
        finish_scan(&mut f, &mut t);
        let raw = extract(&mut t, &b, Part::Output);
        let kept: Vec<_> = raw.lines().filter(|s| !s.contains("error")).collect();
        assert_eq!((f.total, f.matched()), (raw.lines().count(), kept.len()));
        assert_eq!(f.copy_result(&mut t), kept.join("\n"));
        t.feed(b"\r\n");
        t.feed(&b"next\r\n".repeat(100));
        t.history_mut().discard_oldest_block();
        f.detach(&mut t);
        finish_scan(&mut f, &mut t);
        let raw = extract(&mut t, &b, Part::Output);
        assert_eq!(f.total, raw.lines().count());
        assert_eq!(
            f.copy_result(&mut t),
            raw.lines()
                .filter(|s| !s.contains("error"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        t.feed(b"\x1b[3J");
        f.detach(&mut t);
        assert!(!f.scanning() && f.total == 0);
        assert!(f.copy_result(&mut t).is_empty());
    }
    #[test]
    fn extending_a_query_agrees_with_a_full_search_while_output_changes() {
        let mut t = Terminal::new(12, 4, Default::default());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
        let b = t.commands()[0].clone();
        for _ in 0..12 {
            t.feed("OK\r\nERROR 日本語の長い行\r\nerror short\r\n".as_bytes());
        }
        let mut f = Filter::new(&mut t, &b, false, 12);
        for text in ["e", "r", "ror", " ", "日", "本語", "\t\r\n", "なし"] {
            let cols = t.cols();
            f.scroll_by(-3, 2);
            f.extend_query(text, cols);
            let check = |f: &Filter, t: &mut Terminal| {
                let mut all = Filter::new(t, &b, false, cols);
                all.query.clone_from(&f.query);
                all.apply(cols);
                assert_eq!((f.total, &f.lines), (all.total, &all.lines));
                assert_eq!(f.row_count(), all.row_count());
                assert_eq!(f.result(), all.result());
                if f.offset == 0 {
                    assert!(f.visible_rows(usize::MAX).eq(all.visible_rows(usize::MAX)));
                }
            };
            check(&f, &mut t);
            t.feed("other\r\nerror 日本語\r\nERROR\r\n".as_bytes());
            f.refresh(&mut t, &b, cols);
            check(&f, &mut t);
            let width = if cols == 12 { 34 } else { 12 };
            t.resize(width, 4);
            f.reflow(width, 2);
        }
        assert_eq!(f.query, "error 日本語なし");
        assert_eq!(f.matched(), 0);
        f.extend_query(&"字".repeat(600), 12);
        assert_eq!(f.query.chars().count(), 512);
    }

    #[test]
    fn final_sigma_and_exclusion_can_bring_back_a_hidden_line() {
        let mut t = Terminal::new(30, 10, Default::default());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
        t.feed("ΑΣΑ\r\nΑΣ\r\nother\r\n".as_bytes());
        let b = t.commands()[0].clone();
        let mut f = Filter::new(&mut t, &b, false, 30);
        f.extend_query("ΑΣ", 30);
        assert_eq!(f.result(), "ΑΣ");
        f.extend_query("Α", 30);
        assert_eq!(f.result(), "ΑΣΑ");
        f.exclude = true;
        f.apply(30);
        assert_eq!(f.matched(), 2);
        f.extend_query("Α", 30);
        assert_eq!(f.matched(), 3);
    }

    #[test]
    fn live_filter_only_reindexes_the_mutable_tail() {
        let mut t = Terminal::new(16, 4, Default::default());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
        let b = t.commands()[0].clone();
        let mut f = Filter::new(&mut t, &b, false, 16);
        for i in 0..80 {
            let text = match i % 5 {
                0 => "error 日本語の長い行を折り返す\r\n",
                1 => "\r\n\r\n",
                2 => "progress 12%",
                3 => "\r\x1b[KERROR 99%",
                _ => "\r\nok\r\n",
            };
            t.feed(text.as_bytes());
            if i == 22 || i == 50 {
                f.query = "error".into();
                f.exclude = i > 22;
                f.apply(t.cols());
            }
            if i == 40 {
                t.resize(10, 7);
                f.reflow(10, 4);
            }
            let cols = t.cols();
            f.refresh(&mut t, &b, cols);
            let expected = extract(&mut t, &b, Part::Output);
            assert_eq!(output(&f), expected, "step {i}");
            let source = output(&f);
            let mut full = source.lines();
            let total = full.clone().count();
            let matches = full
                .by_ref()
                .filter(|line| {
                    f.query.is_empty() || line.to_lowercase().contains(&f.query) != f.exclude
                })
                .collect::<Vec<_>>();
            assert_eq!((f.total, f.matched()), (total, matches.len()));
            assert_eq!(f.result(), matches.join("\n"));
            let expected_rows: Vec<_> = matches
                .into_iter()
                .flat_map(|line| {
                    Wrap::new(line, line.is_ascii(), cols as u16)
                        .map(move |seg| &line[seg.byte_start as usize..seg.byte_end as usize])
                })
                .collect();
            assert_eq!(
                f.visible_rows(usize::MAX).collect::<Vec<_>>(),
                expected_rows,
                "step {i}"
            );
        }
        assert!(f.prefix.as_ref().unwrap().bytes > f.output.end() / 2);
        t.feed(b"\x1b]133;D;0\x07other command");
        let b = t.commands()[0].clone();
        let cols = t.cols();
        f.refresh(&mut t, &b, cols);
        assert_eq!(output(&f), extract(&mut t, &b, Part::Output));
    }

    #[test]
    fn live_filter_drops_only_expired_matches_and_wraps() {
        let mut t = Terminal::new(
            32,
            5,
            hayatty_vt::HistoryConfig {
                block_bytes: 128,
                keep_raw: 0,
                cache_blocks: 0,
                ..Default::default()
            },
        );
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
        let b = t.commands()[0].clone();
        // 小さい出力を保持する経路でも、十分な回数の部分破棄を試す。
        for i in 0..640 {
            t.feed(format!("{i:05} 日本語の ERROR 行\r\n\r\nok\r\n").as_bytes());
        }
        let mut f = Filter::new(&mut t, &b, false, 12);
        let mut cols = 12;
        for i in 0..32 {
            if i % 5 == 0 {
                f.case = i % 2 == 0;
                f.exclude = i % 3 == 0;
                f.query = if i % 4 == 0 {
                    "日本語".into()
                } else {
                    "error".into()
                };
                f.apply(cols);
            } else if i % 5 == 1 {
                f.extend_query(" ", cols);
            }
            if i % 4 == 0 {
                cols = if cols == 12 { 31 } else { 12 };
                f.reflow(cols, 4);
            }
            f.scroll_by(-120, 4);
            let top = f.visible_ranges().next().map(|r| r.start);
            for _ in 0..4 {
                t.history_mut().discard_oldest_block();
            }
            t.feed("新しい日本語の error 行\r\n".as_bytes());
            let before = t.history().stats().unpacked;
            f.refresh(&mut t, &b, cols);
            assert!(t.history().stats().unpacked - before < 10);
            if let Some(top) = top
                && top >= f.output.head
            {
                assert_eq!(f.visible_ranges().next().map(|r| r.start), Some(top));
            }
            assert_like_fresh(&mut t, &b, &f, cols);
        }
        t.feed(b"\x1b]133;D;0\x07other command");
        let b = t.commands()[0].clone();
        f.refresh(&mut t, &b, cols);
        assert_like_fresh(&mut t, &b, &f, cols);
        t.feed(b"\x1b[3J\x1b[2J");
        f.refresh(&mut t, &b, cols);
        assert_like_fresh(&mut t, &b, &f, cols);
    }

    fn assert_like_fresh(t: &mut Terminal, b: &CommandBlock, f: &Filter, cols: usize) {
        let mut all = Filter::new(t, b, f.case, cols);
        all.query.clone_from(&f.query);
        all.exclude = f.exclude;
        all.apply(cols);
        assert_eq!(output(f), extract(t, b, Part::Output));
        assert_eq!(
            (f.total, f.matched(), f.row_count()),
            (all.total, all.matched(), all.row_count())
        );
        assert_eq!(f.result(), all.result());
        assert_eq!(positions(f), positions(&all));
        all.offset = f.offset;
        assert!(f.visible_rows(usize::MAX).eq(all.visible_rows(usize::MAX)));
    }

    /// 一致した行の範囲と、折り返しの続きが始まる行と位置。残っている出力の先頭から数える。
    fn positions(f: &Filter) -> (Vec<Range<usize>>, Vec<(isize, usize)>) {
        let head = f.output.head;
        let lines = f.lines.iter().map(|l| l.start - head..l.end - head);
        let breaks = f.breaks.iter().map(|b| (b.row - f.row_base, b.byte - head));
        (lines.collect(), breaks.collect())
    }

    #[test]
    fn a_finished_filter_drops_expired_lines_without_reading_the_history() {
        let mut state = 393_u32;
        let mut random = |n: u32| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 16) % n
        };
        let config = hayatty_vt::HistoryConfig {
            block_bytes: 512,
            keep_raw: 0,
            cache_blocks: 0,
            ..Default::default()
        };
        let (mut pruned, mut split) = (0, 0);
        for round in 0..80 {
            let mut t = Terminal::new([12, 31, 80][round % 3], 5, config);
            t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
            let running = t.commands()[0].clone();
            let mut width = [9, 20, 80][random(3) as usize];
            // 実行中に開いたフィルタと、終わってから開いたフィルタ。
            let mut f = (round % 2 == 0).then(|| Filter::new(&mut t, &running, false, width));
            for i in 0..250 {
                let line = match random(12) {
                    0 | 1 => String::new(),
                    2 => "0123456789 abcdef ".repeat(random(8) as usize),
                    3 | 4 => format!("{i} 日本語の ERROR 行"),
                    5 => "漢字e\u{301}".repeat(random(20) as usize),
                    // 長さの上限で、履歴の複数の行に分かれる。
                    6 if random(40) == 0 => format!("ERROR {}", "あ".repeat(20_000)),
                    7 => "  ".into(),
                    _ => format!("{i} ok"),
                };
                t.feed(line.as_bytes());
                // 最後は、改行で終わる場合と終わらない場合、空の行の途中で終わる場合。
                let end = ["\r\n", "", "\r\n\x1b[4C"][if i < 249 { 0 } else { random(3) as usize }];
                t.feed(end.as_bytes());
                if i % 50 == 0
                    && let Some(f) = &mut f
                {
                    f.refresh(&mut t, &running, width);
                }
            }
            t.feed(b"\x1b]133;D;0\x07");
            t.feed("other\r\n".repeat(random(12) as usize).as_bytes());
            let b = t.commands()[0].clone();
            let mut f = match f {
                Some(mut f) => {
                    f.refresh(&mut t, &b, width);
                    f
                }
                None => Filter::new(&mut t, &b, false, width),
            };
            while f.total > 0 {
                match random(7) {
                    0 => {
                        f.query = ["", "error", "日本語", "o", "4 ", "漢字e\u{301}漢"]
                            [random(6) as usize]
                            .into();
                        f.case = random(2) == 0;
                        f.exclude = random(3) == 0;
                        f.apply(width);
                    }
                    1 => f.extend_query(["r", " ", "行"][random(3) as usize], width),
                    2 => {
                        width = [9, 20, 80][random(3) as usize];
                        f.reflow(width, 4);
                    }
                    // 終わった後の出力が、画面に残っている末尾を書き換える。
                    3 => t.feed(b"\x1b[1;1Hnew\x1b[5;1H"),
                    4 => t.resize([12, 31, 80][random(3) as usize], 5),
                    _ => t.feed("next\r\n".repeat(random(9) as usize).as_bytes()),
                }
                f.scroll_by(-(random(60) as i32), 4);
                f.refresh(&mut t, &b, width);
                let settled = b.end.unwrap().line < t.first_screen_line_id();
                let top = f.visible_ranges().next().map(|r| r.start);
                for _ in 0..=random(3) {
                    t.history_mut().discard_oldest_block();
                }
                let unpacked = t.history().stats().unpacked;
                f.refresh(&mut t, &b, width);
                if settled && b.end.unwrap().line > t.history().first_id() {
                    assert_eq!(t.history().stats().unpacked, unpacked, "round {round}");
                    pruned += 1;
                    let first = t.history().first_id();
                    split += usize::from(t.line_continues_previous(first));
                    // 読んでいた行が残っていれば、表示位置は動かない。
                    if let Some(top) = top.filter(|&top| top >= f.output.head) {
                        assert_eq!(f.visible_ranges().next().unwrap().start, top);
                    }
                }
                assert_like_fresh(&mut t, &b, &f, width);
            }
            assert!(f.result().is_empty() && f.row_count() == 0);
        }
        assert!(pruned >= 200 && split >= 5, "{pruned} {split}");
    }

    #[test]
    fn pruning_part_of_a_split_line_can_add_or_remove_a_match() {
        for exclude in [true, false] {
            let mut t = Terminal::new(
                80,
                4,
                hayatty_vt::HistoryConfig {
                    block_bytes: 512,
                    ..Default::default()
                },
            );
            t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07HEAD");
            let b = t.commands()[0].clone();
            t.feed("日本語".repeat(14000).as_bytes());
            t.feed(b"\r\nHEAD other\r\nthird\r\n");
            t.feed(&b"ok\r\n".repeat(32));
            let mut f = Filter::new(&mut t, &b, false, 41);
            f.query = "HEAD".into();
            f.exclude = exclude;
            f.apply(41);
            assert!(f.splits.len() >= 4);
            for _ in 0..4 {
                t.history_mut().discard_oldest_block();
                let first = t.history().first_id();
                assert!(t.line_continues_previous(first));
                f.refresh(&mut t, &b, 41);
                assert_like_fresh(&mut t, &b, &f, 41);
                f.reflow(53, 3);
                assert_like_fresh(&mut t, &b, &f, 53);
                f.reflow(41, 3);
            }
        }
    }

    #[test]
    fn live_filter_skips_old_compressed_blocks_and_recovers_after_eviction() {
        let mut t = Terminal::new(
            32,
            5,
            hayatty_vt::HistoryConfig {
                block_bytes: 256,
                budget_bytes: 32 * 1024,
                keep_raw: 0,
                cache_blocks: 0,
                ..Default::default()
            },
        );
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
        t.feed(&b"test 0123456789\r\n".repeat(200));
        let b = t.commands()[0].clone();
        let mut f = Filter::new(&mut t, &b, false, 32);
        assert_eq!(f.total, 200);
        let before = t.history().stats().unpacked;
        assert!(before > 10);
        t.feed(b"next\r\n");
        f.refresh(&mut t, &b, 32);
        assert_eq!(f.total, 201);
        assert!(t.history().stats().unpacked - before <= 3);
        t.feed(&b"new data\r\n".repeat(10_000));
        assert!(t.history().first_id() > b.output.line);
        f.refresh(&mut t, &b, 32);
        finish_scan(&mut f, &mut t);
        let result = f.copy_result(&mut t);
        assert_eq!(result, extract(&mut t, &b, Part::Output));
        assert_eq!(f.total, result.lines().count());
        assert!(!result.contains("test"));
    }

    #[test]
    fn filter_reflows_from_the_same_text_and_keeps_empty_lines() {
        let mut t = Terminal::new(20, 4, Default::default());
        let text = "abcd日本語\n\néÉe\u{301}\n0123456789\n\nlast";
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07show\r\n\x1b]133;C\x07");
        t.feed(text.replace('\n', "\r\n").as_bytes());
        t.feed(b"\r\n\x1b]133;D;0\x07");
        let b = t.commands()[0].clone();
        let mut f = Filter::new(&mut t, &b, false, 5);
        assert_eq!(f.result(), text);
        assert_eq!(
            f.visible_rows(4).collect::<Vec<_>>(),
            ["abcd", "日本", "語", ""]
        );
        f.offset = 5;
        f.reflow(10, 2);
        assert_eq!(f.visible_rows(2).collect::<Vec<_>>(), ["0123456789", ""]);
        assert_eq!(f.result(), text);
        f.query = "É".into();
        f.apply(2);
        assert_eq!(f.result(), "éÉe\u{301}");
        f.query = "missing".into();
        f.apply(2);
        assert_eq!(f.matched(), 0);
        assert_eq!(f.result(), "");
        assert_eq!(f.visible_rows(1).count(), 0);
    }

    #[test]
    fn copy_uses_each_prompts_last_symbol_once_and_preserves_output() {
        for (prompt, shell, symbol) in [
            ("PS C:\\開発\\Hayatty> ", "PowerShell", ">"),
            ("user@host:~$ ", "PowerShell", "$"),
            ("ホスト\r\n\x1b[32m%\x1b[0m ", "zsh", "%"),
            ("root# ", "zsh", "#"),
            ("❯ ", "PowerShell", ">"),
            ("❯ ", "zsh", "$"),
        ] {
            let mut t = Terminal::new(16, 5, Default::default());
            t.feed(format!("\x1b]133;A\x07{prompt}\x1b]133;B\x07echo 日本語の長いコマンド\r\n\x1b]133;C\x07first\r\nsecond\r\n\x1b]133;D;0\x07").as_bytes());
            let b = t.commands()[0].clone();
            let command = format!("{symbol} echo 日本語の長いコマンド");
            assert_eq!(with_prompt(&mut t, &b, Part::Command, shell), command);
            assert_eq!(
                with_prompt(&mut t, &b, Part::Both, shell),
                format!("{command}\nfirst\nsecond")
            );
            assert_eq!(extract(&mut t, &b, Part::Output), "first\nsecond");
            assert_eq!(
                extract(&mut t, &b, Part::Command),
                "echo 日本語の長いコマンド"
            );
        }
    }

    fn encode(command: &str) -> String {
        command.bytes().map(|b| format!("%{b:02X}")).collect()
    }

    // 右側に `1 I` を出す zsh で `lines` を実行したときの出力。右側は、入力を待つ前に書いてある。
    fn run_in_zsh(t: &mut Terminal, lines: &[&str], output: &str) -> CommandBlock {
        let (right, back) = (t.cols() - 6, t.cols() - 3);
        let typed = lines.join("\r\r\n\r\x1b[Jfor> \x1b[K");
        let url = encode(&lines.join("\n"));
        t.feed(
            format!(
                "\x1b]133;A;cwd=/tmp\x07$ \x1b]133;B\x07\x1b[K\x1b[{right}C1 I\x1b[{back}D{typed}\r\r\n\
                 \x1b]133;C;cmdline_url={url}\x07{output}\x1b]133;D;0\x07"
            )
            .as_bytes(),
        );
        t.commands().back().unwrap().clone()
    }

    #[test]
    fn output_that_ends_at_the_right_edge_is_copied_to_the_last_character() {
        for output in ["1234567890", "日本語日本", "12345678901234567890"] {
            let mut t = Terminal::new(10, 8, Default::default());
            t.feed(
                format!("\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07{output}").as_bytes(),
            );
            for mark in ["", "\x1b]133;D;0\x07"] {
                t.feed(mark.as_bytes());
                let b = t.commands()[0].clone();
                assert_eq!(extract(&mut t, &b, Part::Output), output);
                assert_eq!(extract(&mut t, &b, Part::Both), format!("run\n{output}"));
                let mut filter = Filter::new(&mut t, &b, false, 10);
                assert_eq!(filter.result(), output);
                filter.query = output.into();
                filter.apply(10);
                assert_eq!(filter.result(), output);
            }
        }
    }

    #[test]
    fn copies_and_filters_stay_the_same_while_a_very_long_line_leaves_the_screen() {
        for long in ["x".repeat(17_000), "日本語".repeat(6000)] {
            let mut t = Terminal::new(80, 24, Default::default());
            let runs = [("long", long.as_str()), ("echo next", "next")];
            for (command, output) in runs {
                t.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n").as_bytes());
                t.feed(format!("\x1b]133;C\x07{output}\r\n\x1b]133;D;0\x07").as_bytes());
            }
            let blocks = [0, 1].map(|n| t.commands()[n].clone());
            let mut filters = blocks.each_ref().map(|b| Filter::new(&mut t, b, false, 80));
            for lines in 0..300 {
                for ((command, output), (b, f)) in runs.iter().zip(blocks.iter().zip(&mut filters))
                {
                    assert_eq!(extract(&mut t, b, Part::Command), *command, "{lines}");
                    assert_eq!(extract(&mut t, b, Part::Output), *output, "{lines}");
                    f.refresh(&mut t, b, 80);
                    assert_eq!(f.result(), *output, "{lines}");
                }
                t.feed(b"more\r\n");
            }
        }
    }

    #[test]
    fn right_and_continuation_prompts_are_left_out_of_a_copied_command() {
        for lines in [
            &["echo hello"][..],
            &["echo 日本語 100%"],
            &["for i in 1 2; do", "echo $i", "done"],
            &[
                "if true; then",
                "",
                "  echo 折り返して 2 行に分かれる長い行",
                "fi",
            ],
        ] {
            let mut t = Terminal::new(40, 12, Default::default());
            let b = run_in_zsh(&mut t, lines, "one\r\n\r\ntwo\r\n");
            let command = lines.join("\n");
            let both = format!("{command}\none\n\ntwo");
            assert_eq!(extract(&mut t, &b, Part::Command), command);
            assert_eq!(extract(&mut t, &b, Part::Both), both);
            assert_eq!(
                with_prompt(&mut t, &b, Part::Command, "zsh"),
                format!("$ {command}")
            );
            assert_eq!(
                with_prompt(&mut t, &b, Part::Both, "zsh"),
                format!("$ {both}")
            );
            assert_eq!(Filter::new(&mut t, &b, false, 40).command, command);
            assert_eq!(extract(&mut t, &b, Part::Output), "one\n\ntwo");
            assert_eq!(extract(&mut t, &b, Part::Prompt), "$ ");
            assert_eq!(extract(&mut t, &b, Part::Directory), "/tmp");
        }
    }

    #[test]
    fn a_right_prompt_makes_no_other_difference_to_a_copy() {
        const PARTS: [Part; 4] = [Part::Command, Part::Output, Part::Both, Part::Prompt];
        for command in [
            "ls",
            "echo  日本語  ",
            "echo 折り返して 2 行に分かれる長いコマンド",
        ] {
            for output in ["", "\r\n", "one", "one\r\n", "\r\none\r\n\r\n"] {
                // シェルがコマンドを伝えても、右側のプロンプトが無ければ画面から取り出す。
                let [before, plain] =
                    ["", &format!(";cmdline_url={}", encode(command))].map(|info| {
                        let mut t = Terminal::new(40, 8, Default::default());
                        t.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n").as_bytes());
                        t.feed(format!("\x1b]133;C{info}\x07{output}\x1b]133;D;0\x07").as_bytes());
                        let b = t.commands()[0].clone();
                        assert!(b.command.is_none());
                        PARTS.map(|part| extract(&mut t, &b, part))
                    });
                assert_eq!(plain, before);
                assert_eq!(plain[0], command);

                let mut t = Terminal::new(60, 8, Default::default());
                let b = run_in_zsh(&mut t, &[command], output);
                assert!(b.command.is_some());
                assert_eq!(PARTS.map(|part| extract(&mut t, &b, part)), before);
            }
        }
    }

    #[test]
    fn a_command_whose_first_line_left_the_history_is_copied_like_any_other() {
        let mut t = Terminal::new(
            40,
            4,
            hayatty_vt::HistoryConfig {
                block_bytes: 256,
                ..Default::default()
            },
        );
        let b = run_in_zsh(&mut t, &["if true; then", "seq 1 90", "fi"], "");
        t.feed(&b"output\r\n".repeat(90));
        while t.history().first_id() <= b.input.line {
            t.history_mut().discard_oldest_block();
        }
        let end = Some(t.cursor_position());
        let b = CommandBlock { end, ..b };
        let screen = CommandBlock {
            command: None,
            ..b.clone()
        };
        for part in [Part::Command, Part::Both] {
            let copied = extract(&mut t, &b, part);
            assert_eq!(copied, extract(&mut t, &screen, part));
            assert_eq!(copied, with_prompt(&mut t, &b, part, "zsh"));
        }
    }

    /// zsh 5.9 と同じ順に書いて、アプリの表示とコピーを確かめる。プロンプトを描く前に、そこから下を
    /// 消す。`133;B` は `PROMPT` の最後にあるので、描き直すたびに届く。
    struct Zsh {
        app: crate::app::App,
        prompt: &'static str,
        /// 実行した行に描き直すプロンプト。`133;B` は無い。
        short: Option<&'static str>,
        right: &'static str,
        marks_only: bool,
    }

    impl Zsh {
        fn new(cols: usize, rows: usize, prompt: &'static str) -> Self {
            let mut app = crate::app::tests::app();
            app.tab_mut().term = Terminal::new(cols, rows, Default::default());
            app.tab_mut().term.feed(b"\x1b]133;A;cwd=/tmp\x07");
            let mut zsh = Self {
                app,
                prompt,
                short: None,
                right: "",
                marks_only: false,
            };
            zsh.draw_prompt();
            zsh
        }

        fn term(&mut self) -> &mut Terminal {
            &mut self.app.tab_mut().term
        }

        fn feed(&mut self, text: &str) {
            self.term().feed(text.as_bytes());
        }

        fn draw_prompt(&mut self) {
            self.feed(&format!("\r\x1b[J{}\x1b]133;B\x07\x1b[K", self.prompt));
            self.draw_right();
        }

        fn draw_right(&mut self) {
            let (right, col) = (self.right, self.term().cursor().1);
            if !right.is_empty() {
                let edge = self.term().cols() - 1;
                let (gap, back) = (edge - right.len() - col, edge - col);
                self.feed(&format!("\x1b[{gap}C{right}\x1b[{back}D"));
            }
        }

        /// `start` から描いたプロンプトを `short` に替えて、`line` と一緒に描き直す。
        fn redraw(&mut self, start: TextPos, short: &str, line: &str) {
            let t = self.term();
            let first = t.row_starts().position(|s| s >= start).unwrap();
            let up = t.cursor().0 - first;
            let up = (up > 0).then(|| format!("\x1b[{up}A"));
            self.feed(&format!("\r\r{}\x1b[J{short}", up.unwrap_or_default()));
            if short != "for> " {
                self.draw_right();
            }
            self.feed(&format!("{line}\x1b[K"));
        }

        /// `lines` を打って実行する。`output` を出して `status` で終わり、次のプロンプトを待つ。
        fn run(&mut self, lines: &[&str], output: &str, status: i32) -> CommandBlock {
            let up = self.prompt.matches('\n').count();
            let (row, _) = self.term().cursor();
            let mut start = self.term().text_pos_of(row - up, 0);
            for (i, line) in lines.iter().enumerate() {
                if i > 0 {
                    start = self.term().cursor_position();
                    self.feed("\r\x1b[Jfor> \x1b[K");
                }
                self.feed(line);
                if let Some(short) = self.short {
                    self.redraw(start, if i == 0 { short } else { "for> " }, line);
                }
                self.feed("\r\r\n");
            }
            let url = format!(";cmdline_url={}", encode(&lines.join("\n")));
            let url = if self.marks_only { "" } else { &url };
            // 出力の後に `%` と、画面の幅に足りない数の空白を書いて、行頭へ戻る。
            let blanks = " ".repeat(self.term().cols() - 1);
            self.feed(&format!(
                "\x1b]133;C{url}\x07{output}%{blanks}\r \r\
                 \x1b]133;D;{status}\x07\x1b]133;A;cwd=/tmp\x07"
            ));
            let block = self.term().commands().back().unwrap().clone();
            self.draw_prompt();
            block
        }

        fn copy(&mut self, b: &CommandBlock, part: Part) -> String {
            extract(self.term(), b, part)
        }

        /// 左端の線が付く画面の行。
        fn guided_rows(&self, b: &CommandBlock) -> Vec<usize> {
            let guided = |row| self.app.block_at(row).is_some_and(|a| a.prompt == b.prompt);
            let rows = 0..self.app.tab().term.rows();
            rows.filter(|&row| guided(row)).collect()
        }

        /// コピーとフィルタの見出しに、打ったコマンドと出力だけが入り、その行に線が付くこと。
        fn check(&mut self, b: &CommandBlock, prompt: &str, command: &str, output: &str) {
            let both = format!("{command}\n{output}");
            let context = format!("{prompt:?} {command:?}");
            assert_eq!(self.copy(b, Part::Prompt), prompt, "{context}");
            assert_eq!(self.copy(b, Part::Command), command, "{context}");
            assert_eq!(self.copy(b, Part::Output), output, "{context}");
            assert_eq!(self.copy(b, Part::Both), both, "{context}");
            let symbol = prompt.trim_end().chars().next_back();
            let symbol = symbol.filter(|c| "$%".contains(*c)).unwrap_or('$');
            let [command_copy, both_copy] =
                [Part::Command, Part::Both].map(|part| self.app.copy_part(part));
            assert_eq!(command_copy, format!("{symbol} {command}"), "{context}");
            assert_eq!(both_copy, format!("{symbol} {both}"), "{context}");
            let cols = self.term().cols();
            assert_eq!(Filter::new(self.term(), b, false, cols).command, command);
            let range = b.prompt..b.end.unwrap();
            let starts = self.term().row_starts().enumerate();
            let rows: Vec<_> = starts
                .filter(|(_, start)| range.contains(start))
                .map(|(row, _)| row)
                .collect();
            assert_eq!(self.guided_rows(b), rows, "{context}");
        }
    }

    fn numbers(count: usize) -> String {
        let lines: Vec<_> = (1..=count).map(|n| n.to_string()).collect();
        lines.join("\r\n") + "\r\n"
    }

    #[test]
    fn a_command_after_clearing_the_screen_has_a_record_of_its_own() {
        for prompt in ["~/project main $ ", "~/project main\r\n$ "] {
            let shown = prompt.replace("\r\n", "\n");
            // 消す前のプロンプトが、画面の途中、一番下、履歴へ流した後の一番下にある。
            for count in [1, 5, 40] {
                let mut z = Zsh::new(30, 9, prompt);
                z.run(&["seq"], &numbers(count), 0);
                z.feed("\x1b[H\x1b[2J");
                z.draw_prompt();
                // 消した行に、前のコマンドの線は残らない。
                assert!((0..9).all(|row| z.app.block_at(row).is_none()));

                let b = z.run(&["seq 4; false"], &numbers(4), 1);
                z.check(&b, &shown, "seq 4; false", "1\n2\n3\n4");
                assert_eq!(b.status, Some(1));
                let height = shown.lines().count() + 4;
                assert_eq!(z.guided_rows(&b), (0..height).collect::<Vec<_>>());

                // 既に履歴にあった行も、画面を消すときに移した行も、前の出力として読める。
                assert_eq!(z.term().commands().len(), 2);
                let old = z.term().commands()[0].clone();
                assert_eq!(z.copy(&old, Part::Command), "seq");
                let kept = numbers(count).replace("\r\n", "\n");
                assert_eq!(z.copy(&old, Part::Output) + "\n", kept);
            }
        }
    }

    #[test]
    fn a_command_keeps_its_record_when_its_prompt_is_shortened() {
        for prompt in ["~/project main $ ", "~/project main\r\n$ "] {
            for (short, right) in [
                ("% ", ""),
                ("❯ ", "12:34"),
                ("[12:34:56] $ ", ""),
                ("\r\n❯ ", ""),
            ] {
                for lines in [
                    &["ls"][..],
                    &["echo hello, a command longer than the prompt"],
                    &["echo 日本語の長いコマンドは画面の右端で折り返して次の行に続く"],
                    &["for i in 1 2; do", "echo $i", "done"],
                ] {
                    let mut z = Zsh::new(60, 16, prompt);
                    (z.short, z.right) = (Some(short), right);
                    for (count, status) in [(1, 0), (3, 1), (20, 2)] {
                        let b = z.run(lines, &numbers(count), status);
                        let output = numbers(count).replace("\r\n", "\n");
                        let short = short.replace("\r\n", "\n");
                        z.check(&b, &short, &lines.join("\n"), output.trim_end());
                        assert_eq!(b.status, Some(status));
                    }
                    assert_eq!(z.term().commands().len(), 3);
                }
            }
        }
    }

    #[test]
    fn output_is_recorded_even_if_the_start_of_the_command_is_unknown() {
        let mut z = Zsh::new(40, 12, "~/project main\r\n$ ");
        z.marks_only = true;
        let b = z.run(&["for i in 1; do", "done"], "1\r\n", 1);
        assert_eq!(z.copy(&b, Part::Command), "for i in 1; do\nfor> done");
        // 短く描き直すと、印だけではコマンドの始まりが分からない。
        z.short = Some("% ");
        let b = z.run(&["echo hello"], "hello\r\n", 3);
        assert_eq!(b.status, Some(3));
        assert_eq!(z.copy(&b, Part::Command), "");
        for part in [Part::Output, Part::Both] {
            assert_eq!(z.app.copy_part(part), "hello");
        }
        assert_eq!(z.guided_rows(&b).len(), 2);
    }

    #[test]
    fn lowercase_shortcuts_hold_for_all_unicode_scalars() {
        // Unicode の表が更新されたときも、変換を省く範囲と例外を検証する。
        for ch in char::MIN..=char::MAX {
            let mut lower = ch.to_lowercase();
            if lower.clone().eq([ch]) {
                continue;
            }
            assert!(!case_invariant(ch), "{ch:?}");
            assert!(!lower.clone().any(case_invariant), "{ch:?}");
            if !ch.is_ascii() && lower.any(|c| c.is_ascii()) {
                assert!(matches!(ch, 'K' | 'İ'), "{ch:?}");
            }
        }
    }

    #[test]
    fn mixed_language_filter_matches_unicode_lowercasing() {
        let mut t = Terminal::new(32, 5, Default::default());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
        let text = "日本語 ERROR\nOK\nKelvin\nİstanbul\nΟΣ\nΟΣΑ\nログ末尾\n日本語K\n語İ\nＡＢＣ 123\nΟΣ\u{301}\nÉ語\nあア#1";
        t.feed(text.replace('\n', "\r\n").as_bytes());
        t.feed(b"\r\n\x1b]133;D;0\x07");
        let b = t.commands()[0].clone();
        let mut f = Filter::new(&mut t, &b, false, 32);
        for query in [
            "error",
            "K",
            "K",
            "i",
            "ログ",
            "ος",
            "οσ",
            "日本語 k",
            "日本語K",
            "語i",
            "\u{307}",
            "ａｂ",
            "123",
            "É語",
            "あア#1",
            "日本語 error",
        ] {
            f.query = query.into();
            f.apply(32);
            let lower = query.to_lowercase();
            let expected = text
                .lines()
                .filter(|s| s.to_lowercase().contains(&lower))
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(f.result(), expected, "{query}");
        }
    }

    #[test]
    fn filter_preserves_logical_lines_and_original_output() {
        let mut t = Terminal::new(32, 5, Default::default());
        t.feed("\x1b]133;A\x07$ \x1b]133;B\x07test\r\n\x1b]133;C\x07OK\r\nError 日本語\r\nerror two\r\n\x1b]133;D;1\x07".as_bytes());
        let b = t.commands()[0].clone();
        let mut f = Filter::new(&mut t, &b, false, 6);
        f.query = "error".into();
        f.apply(6);
        assert_eq!(f.result(), "Error 日本語\nerror two");
        assert_eq!(f.matched(), 2);
        f.case = true;
        f.apply(6);
        assert_eq!(f.result(), "error two");
        f.exclude = true;
        f.apply(6);
        assert_eq!(f.result(), "OK\nError 日本語");
        assert_eq!(
            extract(&mut t, &b, Part::Output),
            "OK\nError 日本語\nerror two"
        );
    }

    #[test]
    fn filter_restores_the_requested_position_after_width_and_height_changes() {
        let mut t = Terminal::new(32, 5, Default::default());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07test\r\n\x1b]133;C\x07");
        t.feed("abc日本語e\u{301}--0123456789abcdefghij\r\n\r\nx\r\n".as_bytes());
        t.feed(b"\x1b]133;D;0\x07");
        let b = t.commands()[0].clone();
        let mut f = Filter::new(&mut t, &b, false, 5);
        f.scroll_by(-3, 2);
        assert_eq!(f.visible_rows(2).collect::<Vec<_>>(), ["34567", "89abc"]);
        for cols in [6, 7, 40, 10, 3, 2, 9, 5] {
            f.reflow(cols, 2);
        }
        assert_eq!(f.visible_rows(2).collect::<Vec<_>>(), ["34567", "89abc"]);
        f.scroll_by(-1, 2);
        f.fit(30);
        assert_eq!(f.offset, 0);
        f.fit(2);
        assert_eq!(f.visible_rows(1).next(), Some("89abc"));
        f.reflow(40, 2);
        assert_eq!(f.row_count(), 3);
        f.query = "missing".into();
        f.apply(40);
        f.reflow(5, 2);
        assert_eq!(f.offset, 0);
        assert_eq!(f.visible_rows(2).next(), None);
    }
}
