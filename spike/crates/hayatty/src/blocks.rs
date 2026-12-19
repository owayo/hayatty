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
pub const MENU: &[(&str, Option<Part>)] = &[
    ("コマンドをコピー", Some(Part::Command)),
    ("出力をコピー", Some(Part::Output)),
    ("コマンドと出力をコピー", Some(Part::Both)),
    ("プロンプトをコピー", Some(Part::Prompt)),
    ("作業フォルダをコピー", Some(Part::Directory)),
    ("出力をフィルタ", None),
];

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
    rows: usize,
    total: usize,
    matched: usize,
}

pub struct Filter {
    pub block: TextPos,
    pub command: String,
    pub query: String,
    pub case: bool,
    pub exclude: bool,
    pub offset: usize,
    pub total: usize,
    pub matched: usize,
    // 表示行は元の出力を参照する。コピー時にだけ折り返しをつなぎ直す。
    rows: Vec<Range<usize>>,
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
            total: 0,
            matched: 0,
            rows: vec![],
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
            self.rows.truncate(p.rows);
            self.total = p.total;
            self.matched = p.matched;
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
        self.offset = self.offset.min(self.rows.len().saturating_sub(1));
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
            rows: self.rows.len(),
            total: self.total,
            matched: self.matched,
        });
    }
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }
    pub fn visible_rows(&self, count: usize) -> impl Iterator<Item = &str> {
        self.rows
            .iter()
            .skip(self.offset)
            .take(count)
            .map(|r| &self.output[r.clone()])
    }
    pub fn result(&self) -> String {
        let mut text = String::new();
        let mut end = None;
        for row in &self.rows {
            if end.is_some_and(|previous| previous != row.start) {
                text.push('\n');
            }
            text.push_str(&self.output[row.clone()]);
            end = Some(row.end);
        }
        text
    }
    pub fn reflow(&mut self, cols: usize, visible: usize) {
        let anchor = self.rows.get(self.offset).map_or(0, |r| r.start);
        self.apply(cols);
        self.offset = self
            .rows
            .partition_point(|r| r.start <= anchor)
            .saturating_sub(1)
            .min(self.rows.len().saturating_sub(visible));
    }
    pub fn apply(&mut self, cols: usize) {
        self.offset = 0;
        self.clear_matches();
        let mut start = 0;
        if let Some(mut p) = self.prefix.take() {
            start = p.bytes;
            self.index(0..start, cols);
            p.rows = self.rows.len();
            p.total = self.total;
            p.matched = self.matched;
            self.prefix = Some(p);
        }
        self.index(start..self.output.len(), cols);
    }
    fn clear_matches(&mut self) {
        self.total = 0;
        self.matched = 0;
        self.rows.clear();
    }
    fn index(&mut self, bytes: Range<usize>, cols: usize) {
        if bytes.is_empty() {
            return;
        }
        let lower = (!self.case).then(|| self.query.to_lowercase());
        let query = lower.as_deref().unwrap_or(&self.query);
        let ascii_query = query.is_ascii();
        let mut scratch = String::new();
        let mut next = bytes.start;
        for raw in self.output[bytes].split_inclusive('\n') {
            let base = next;
            next += raw.len();
            let line = raw
                .strip_suffix('\n')
                .map_or(raw, |s| s.strip_suffix('\r').unwrap_or(s));
            self.total += 1;
            let ascii = line.is_ascii();
            if !query.is_empty() {
                let found = if self.case {
                    line.contains(query)
                } else if ascii {
                    scratch.clear();
                    scratch.push_str(line);
                    scratch.make_ascii_lowercase();
                    scratch.contains(query)
                } else if ascii_query {
                    // 日本語のログから英字を探す場合も行ごとの確保を避ける。
                    // K や İ も小文字化で ASCII を含むため、ASCII 部分だけの変換はしない。
                    scratch.clear();
                    for ch in line.chars() {
                        if ch.is_ascii() {
                            scratch.push(ch.to_ascii_lowercase());
                        } else {
                            scratch.extend(ch.to_lowercase());
                        }
                    }
                    scratch.contains(query)
                } else {
                    // 語末の Σ など、前後の文字によって小文字の形が変わる。
                    line.to_lowercase().contains(query)
                };
                if found == self.exclude {
                    continue;
                }
            }
            self.matched += 1;
            if line.len() <= cols {
                self.rows.push(base..base + line.len());
            } else {
                for seg in Wrap::new(line, ascii, cols as u16) {
                    self.rows
                        .push(base + seg.byte_start as usize..base + seg.byte_end as usize);
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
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
            assert_eq!((f.total, f.matched), (total, matches.len()));
            assert_eq!(f.result(), matches.join("\n"));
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
        assert_eq!(f.matched, 0);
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
    fn mixed_language_filter_matches_unicode_lowercasing() {
        let mut t = Terminal::new(32, 5, Default::default());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
        let text = "日本語 ERROR\nOK\nKelvin\nİstanbul\nΟΣ\nΟΣΑ\nログ末尾";
        t.feed(text.replace('\n', "\r\n").as_bytes());
        t.feed(b"\r\n\x1b]133;D;0\x07");
        let b = t.commands()[0].clone();
        let mut f = Filter::new(&mut t, &b, false, 32);
        for query in ["error", "K", "i", "ログ", "ος", "οσ"] {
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
        assert_eq!(f.matched, 2);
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
}
