use hayatty_vt::{CommandBlock, Terminal, TextPos, wrap::Wrap};
use std::ops::Range;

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
    let (start, end) = match part {
        Part::Command => (block.input, block.output),
        Part::Output => (block.output, end),
        Part::Both => (block.input, end),
        Part::Prompt => (block.prompt, block.input),
        Part::Directory => return block.cwd.clone(),
    };
    let mut text = term.extract_text(start, end);
    if text.ends_with('\n') {
        text.pop();
    }
    text
}

/// Read just the prompt suffix for this block. Never copy a username or path implicitly.
pub fn with_prompt(term: &mut Terminal, block: &CommandBlock, part: Part, shell: &str) -> String {
    let mut text = extract(term, block, part);
    if text.is_empty() || block.input.line < term.history().first_id() {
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
    first: TextPos,
    next: TextPos,
    bytes: usize,
    breaks: usize,
    width_bound: usize,
    total: usize,
    matched: usize,
}

// 折り返しの続きが始まる表示行と、元の出力でのバイト位置。
struct Continuation {
    row: usize,
    byte: usize,
}

// 短い行は UTF-8 のバイト数を幅の上限とする。実際に折り返しを調べた行は、
// 全角や結合文字も含めて数えたセル数を、次のリサイズで再利用する。
fn wrap_line(
    breaks: &mut Vec<Continuation>,
    line: &str,
    index: usize,
    base: usize,
    cols: usize,
) -> usize {
    if line.len() <= cols {
        return line.len();
    }
    let mut width = 0;
    for seg in Wrap::new(line, line.is_ascii(), cols as u16) {
        if seg.byte_start != 0 {
            breaks.push(Continuation {
                row: index + 1 + breaks.len(),
                byte: base + seg.byte_start as usize,
            });
        }
        width = seg.cell_start as usize + usize::from(seg.cells);
    }
    width
}

// 絞り込みや幅の変更で大きく減った索引を返す。小さな変動では確保し直さない。
fn trim_index<T>(items: &mut Vec<T>) {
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

pub struct Filter {
    pub block: TextPos,
    pub command: String,
    pub query: String,
    pub case: bool,
    pub exclude: bool,
    offset: usize,
    anchor: Option<usize>,
    pub total: usize,
    // 検索は論理行単位。幅を変えるときは一致した行の折り返しだけを作り直す。
    lines: Vec<Range<usize>>,
    breaks: Vec<Continuation>,
    width_bound: usize,
    output: String,
    prefix: Option<FilterPrefix>,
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
            offset: 0,
            anchor: None,
            total: 0,
            lines: vec![],
            breaks: vec![],
            width_bound: 0,
            output: String::new(),
            prefix: None,
            pending: false,
        };
        f.refresh(term, b, cols);
        f
    }
    pub fn refresh(&mut self, term: &mut Terminal, b: &CommandBlock, cols: usize) {
        self.pending = false;
        let first = b.output.max(TextPos {
            line: term.history().first_id(),
            cell: 0,
        });
        let end = b.end.unwrap_or_else(|| term.cursor_position());
        let screen = term.first_screen_line_id();
        let mut start = first;
        if let Some(p) = &self.prefix
            && p.first == first
            && p.next.line <= screen
            && p.next <= end
        {
            start = p.next;
            self.output.truncate(p.bytes);
            self.lines.truncate(p.matched);
            self.breaks.truncate(p.breaks);
            self.width_bound = p.width_bound;
            self.total = p.total;
            self.anchor = self.anchor.filter(|&byte| byte < p.bytes);
        } else {
            self.prefix = None;
            self.output.clear();
            self.clear_matches();
        }

        // 最後の履歴行から読み直すと、出力末尾の改行を除いても境界が変わらない。
        // 長さの上限で分割された行の途中には境界を置かない。
        let next = TextPos {
            line: screen.saturating_sub(1),
            cell: 0,
        };
        if b.end.is_none()
            && next > start
            && screen <= end.line
            && !term.alternate_screen()
            && term
                .history_mut()
                .with_line(next.line, |l| !l.continues_previous())
                == Some(true)
        {
            let from = self.output.len();
            self.append(term.extract_text(start, next));
            self.index(from..self.output.len(), cols);
            self.remember(first, next);
            start = next;
        }
        let from = self.output.len();
        let mut tail = term.extract_text(start, end);
        if tail.ends_with('\n') {
            tail.pop();
        }
        self.append(tail);
        self.index(from..self.output.len(), cols);
        self.offset = self.offset.min(self.row_count().saturating_sub(1));
    }
    fn append(&mut self, text: String) {
        if self.output.is_empty() {
            self.output = text;
        } else {
            self.output.push_str(&text);
        }
    }
    fn remember(&mut self, first: TextPos, next: TextPos) {
        self.prefix = Some(FilterPrefix {
            first,
            next,
            bytes: self.output.len(),
            breaks: self.breaks.len(),
            width_bound: self.width_bound,
            total: self.total,
            matched: self.matched(),
        });
    }
    pub fn matched(&self) -> usize {
        self.lines.len()
    }
    pub fn row_count(&self) -> usize {
        self.lines.len() + self.breaks.len()
    }
    fn visible_ranges(&self) -> impl Iterator<Item = Range<usize>> {
        // 先頭だけ二分探索し、後は表示行に合わせて折り返し位置をたどる。
        let mut next = self.breaks.partition_point(|b| b.row < self.offset);
        (self.offset..self.row_count()).map(move |row| {
            let start = self.breaks.get(next).filter(|b| b.row == row);
            next += usize::from(start.is_some());
            let end = self.breaks.get(next).filter(|b| b.row == row + 1);
            let line = &self.lines[row - next];
            start.map_or(line.start, |b| b.byte)..end.map_or(line.end, |b| b.byte)
        })
    }
    pub fn visible_rows(&self, count: usize) -> impl Iterator<Item = &str> {
        self.visible_ranges().take(count).map(|r| &self.output[r])
    }
    pub fn result(&self) -> String {
        let size =
            self.lines.iter().map(Range::len).sum::<usize>() + self.lines.len().saturating_sub(1);
        let mut text = String::with_capacity(size);
        for (i, line) in self.lines.iter().enumerate() {
            if i != 0 {
                text.push('\n');
            }
            text.push_str(&self.output[line.clone()]);
        }
        text
    }
    pub fn scroll_by(&mut self, lines: i32, visible: usize) {
        self.anchor = None;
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
        let last = self.row_count().saturating_sub(visible);
        if self.offset > last {
            self.keep_position();
        }
        if let Some(byte) = self.anchor {
            let line = self
                .lines
                .partition_point(|l| l.start <= byte)
                .saturating_sub(1);
            let extra = self.breaks.partition_point(|b| b.byte <= byte);
            self.offset = (line + extra).min(last);
        }
    }
    pub fn reflow(&mut self, cols: usize, visible: usize) {
        self.keep_position();
        self.rebuild_wrapping(cols);
        self.fit(visible);
    }
    fn rebuild_wrapping(&mut self, cols: usize) {
        self.breaks.clear();
        if self.width_bound > cols {
            let mut bound = 0;
            for (i, line) in self.lines.iter().enumerate() {
                let width = wrap_line(
                    &mut self.breaks,
                    &self.output[line.clone()],
                    i,
                    line.start,
                    cols,
                );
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
        if self.exclude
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
            self.lines
                .retain(|range| matches(&self.output[range.clone()]));
        }
        trim_index(&mut self.lines);
        if let Some(p) = &mut self.prefix {
            p.matched = self.lines.partition_point(|line| line.start < p.bytes);
        }
        self.rebuild_wrapping(cols);
    }
    pub fn apply(&mut self, cols: usize) {
        self.offset = 0;
        self.clear_matches();
        let mut start = 0;
        if let Some(mut p) = self.prefix.take() {
            start = p.bytes;
            self.index(0..start, cols);
            p.breaks = self.breaks.len();
            p.width_bound = self.width_bound;
            p.total = self.total;
            p.matched = self.matched();
            self.prefix = Some(p);
        }
        self.index(start..self.output.len(), cols);
        trim_index(&mut self.lines);
        trim_index(&mut self.breaks);
    }
    fn clear_matches(&mut self) {
        self.total = 0;
        self.anchor = None;
        self.lines.clear();
        self.breaks.clear();
        self.width_bound = 0;
    }
    fn index(&mut self, bytes: Range<usize>, cols: usize) {
        if bytes.is_empty() {
            return;
        }
        let mut matches = line_matcher(&self.query, self.case);
        let mut next = bytes.start;
        for raw in self.output[bytes].split_inclusive('\n') {
            let base = next;
            next += raw.len();
            let line = raw
                .strip_suffix('\n')
                .map_or(raw, |s| s.strip_suffix('\r').unwrap_or(s));
            self.total += 1;
            if !self.query.is_empty() && matches(line) == self.exclude {
                continue;
            }
            let width = wrap_line(&mut self.breaks, line, self.lines.len(), base, cols);
            self.width_bound = self.width_bound.max(width);
            self.lines.push(base..base + line.len());
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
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
            assert_eq!(f.output, expected, "step {i}");
            let mut full = f.output.lines();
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
        assert!(f.prefix.as_ref().unwrap().bytes > f.output.len() / 2);
        t.feed(b"\x1b]133;D;0\x07other command");
        let b = t.commands()[0].clone();
        let cols = t.cols();
        f.refresh(&mut t, &b, cols);
        assert_eq!(f.output, extract(&mut t, &b, Part::Output));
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
        assert_eq!(f.output, extract(&mut t, &b, Part::Output));
        assert!(!f.result().contains("test"));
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
