use hayatty_vt::{CommandBlock, Terminal, TextPos, wrap::Wrap};
use std::{collections::VecDeque, ops::Range};
mod buffered;
mod output;
mod paged;
mod query;
mod viewport;

use output::Output;
use paged::Paged;
use query::Query;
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
    let end = block.end.unwrap_or_else(|| term.primary_cursor_position());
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
    append_primary(term, start, end, &mut text);
    if text.ends_with('\n') {
        text.pop();
    }
    text
}

fn append_primary(term: &mut Terminal, start: TextPos, end: TextPos, text: &mut String) {
    let _ = term.visit_primary_text(start, end, |newline, piece| {
        if newline {
            text.push('\n');
        }
        text.push_str(piece);
        Some(())
    });
}

/// Read just the prompt suffix for this block. Never copy a username or path implicitly.
pub fn with_prompt(term: &mut Terminal, block: &CommandBlock, part: Part, shell: &str) -> String {
    let mut text = extract(term, block, part);
    // The command is not part of the text if its position is unknown or it left the history.
    // A command that cleared the screen is kept in the record, with no text of its own left.
    let unknown = block.input == block.output && block.command.is_none();
    if text.is_empty() || unknown || block.input < term.history().first_pos() {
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

fn line_content(raw: &str) -> &str {
    raw.strip_suffix('\n')
        .map_or(raw, |s| s.strip_suffix('\r').unwrap_or(s))
}

pub struct Filter {
    pub block: TextPos,
    pub command: String,
    pub pending: bool,
    query: Query,
    // 読み出した範囲の先頭。履歴がここより先まで消えたら、その分を取り除く。
    first: TextPos,
    index: Index,
}

// 区間検索に切り替えた時点で、本文と行ごとの索引をまとめて解放する。
enum Index {
    Buffered(Buffered),
    Paged(Paged),
}

impl Filter {
    pub fn new(term: &mut Terminal, b: &CommandBlock, case: bool, cols: usize) -> Self {
        let mut f = Self {
            block: b.prompt,
            command: extract(term, b, Part::Command),
            pending: false,
            query: Query {
                case,
                ..Query::default()
            },
            first: b.output,
            index: Index::Buffered(Buffered::default()),
        };
        f.refresh(term, b, cols);
        f
    }

    /// 画面を消したコマンドの記録を、動いた先で追い直す。検索語はそのまま使う。
    pub fn follow(&mut self, block: TextPos) {
        self.block = block;
        self.index = Index::Buffered(Buffered::default());
        self.pending = true;
    }

    /// 読み出した行が、履歴から消えたか。それより前の行だけが消えても、結果は変わらない。
    pub fn expired(&self, term: &Terminal) -> bool {
        (self.total() > 0 || self.scanning()) && self.first < term.history().first_pos()
            || matches!(&self.index, Index::Paged(scan) if scan.screen_moved(term))
    }

    /// コマンドの記録が無くなったら、最後に把握した終端より先は追わない。
    pub fn detach(&mut self, term: &mut Terminal) {
        self.pending = false;
        match &mut self.index {
            Index::Buffered(_) => self.first.line = u64::MAX,
            Index::Paged(scan) => {
                self.first = self.first.max(term.history().first_pos());
                scan.retain(term, self.first, &self.query);
            }
        }
    }

    pub fn refresh(&mut self, term: &mut Terminal, b: &CommandBlock, cols: usize) {
        self.pending = false;
        let first = b.output.max(term.history().first_pos());
        let end = b.end.unwrap_or_else(|| term.primary_cursor_position());
        let previous = std::mem::replace(&mut self.first, first);
        match &mut self.index {
            Index::Paged(scan) => {
                scan.update(term, first, end, cols, &self.query);
            }
            Index::Buffered(buffer) => {
                // バイト数の上限は索引を作り直す途中で分かる。更新前の表示行を控えておく。
                let position = buffer.page_position(previous, first);
                if buffer
                    .try_refresh(
                        term,
                        previous,
                        first..end,
                        b.end.is_none(),
                        cols,
                        &self.query,
                    )
                    .is_none()
                {
                    let visible = buffer.visible.unwrap_or_else(|| term.rows());
                    self.index =
                        Index::Paged(Paged::from_buffer(first, end, cols, visible, position));
                    self.step(term);
                }
            }
        }
    }

    pub fn scanning(&self) -> bool {
        matches!(&self.index, Index::Paged(scan) if scan.pending())
    }

    pub fn step(&mut self, term: &mut Terminal) {
        if let Index::Paged(scan) = &mut self.index {
            scan.step(term, &self.query);
        }
    }

    pub fn hide(&mut self) {
        if let Index::Paged(scan) = &mut self.index {
            scan.hide();
        }
    }

    pub fn copy_result(&self, term: &mut Terminal) -> String {
        match &self.index {
            Index::Buffered(buffer) => buffer.result(),
            Index::Paged(scan) => scan.result(term, self.first, &self.query),
        }
    }

    pub fn total(&self) -> usize {
        match &self.index {
            Index::Buffered(buffer) => buffer.total,
            Index::Paged(scan) => scan.total,
        }
    }

    pub fn matched(&self) -> usize {
        match &self.index {
            Index::Buffered(buffer) => buffer.lines.len(),
            Index::Paged(scan) => scan.matched,
        }
    }

    #[cfg(test)]
    pub fn row_count(&self) -> usize {
        match &self.index {
            Index::Buffered(buffer) => buffer.row_count(),
            Index::Paged(scan) => scan.rows(),
        }
    }

    pub fn visible_rows(&self, count: usize) -> impl Iterator<Item = &str> {
        let (buffer, scan) = match &self.index {
            Index::Buffered(buffer) => (Some(buffer), None),
            Index::Paged(scan) => (None, Some(scan)),
        };
        buffer
            .into_iter()
            .flat_map(Buffered::visible_rows)
            .chain(scan.into_iter().flat_map(Paged::visible_rows))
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
        (self.total(), self.matched(), hash.finish())
    }

    pub fn scroll_by(&mut self, lines: i32, visible: usize) {
        match &mut self.index {
            Index::Buffered(buffer) => buffer.scroll_by(lines, visible),
            Index::Paged(scan) => scan.scroll(lines, visible),
        }
    }

    pub fn fit(&mut self, visible: usize) {
        match &mut self.index {
            Index::Buffered(buffer) => buffer.fit(visible),
            Index::Paged(scan) => scan.scroll(0, visible),
        }
    }

    pub fn reflow(&mut self, cols: usize, visible: usize) {
        match &mut self.index {
            Index::Buffered(buffer) => buffer.reflow(cols, visible),
            Index::Paged(scan) => scan.reset(self.first, cols, visible),
        }
    }

    pub fn query(&self) -> &str {
        &self.query.text
    }

    pub fn case_sensitive(&self) -> bool {
        self.query.case
    }

    pub fn excluding(&self) -> bool {
        self.query.exclude
    }

    pub fn toggle_case(&mut self, cols: usize) {
        self.query.case = !self.query.case;
        self.apply(cols);
    }

    pub fn toggle_exclude(&mut self, cols: usize) {
        self.query.exclude = !self.query.exclude;
        self.apply(cols);
    }

    pub fn backspace(&mut self, cols: usize) {
        use unicode_segmentation::UnicodeSegmentation;
        if let Some((i, _)) = self.query.text.grapheme_indices(true).next_back() {
            self.query.text.truncate(i);
            self.apply(cols);
        }
    }

    pub fn extend_query(&mut self, text: &str, cols: usize) {
        let Some(before) = self.query.extend(text) else {
            return;
        };
        if !self.query.can_narrow(before) {
            self.apply(cols);
            return;
        }
        match &mut self.index {
            Index::Buffered(buffer) if buffer.lines.len() < buffer.total => {
                buffer.narrow(&self.query, cols);
            }
            Index::Paged(scan) => scan.narrow(self.first, cols),
            _ => self.apply(cols),
        }
    }

    /// 現在の検索条件で、出力の先頭から絞り込み直す。
    pub fn apply(&mut self, cols: usize) {
        match &mut self.index {
            Index::Buffered(buffer) => buffer.apply(&self.query, cols),
            Index::Paged(scan) => scan.restart(self.first, cols),
        }
    }
}

#[derive(Default)]
struct Buffered {
    offset: usize,
    // 検索欄と見出しがあるため、フィルタに収まる行数は端末の行数とは異なる。
    visible: Option<usize>,
    viewport: Option<Viewport>,
    anchor: Option<usize>,
    total: usize,
    // 検索は論理行単位。幅を変えるときは一致した行の折り返しだけを作り直す。
    lines: VecDeque<Range<usize>>,
    breaks: VecDeque<Continuation>,
    // 先頭を捨てるたびに、残った折り返し位置を全件書き換えずに済むようにする。
    row_base: isize,
    splits: VecDeque<(u64, usize)>,
    width_bound: usize,
    output: Output,
    prefix: Option<FilterPrefix>,
}

enum PagePosition {
    Start,
    Byte(usize),
    End,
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

// 履歴との境界をまたぐ 1 行。本文は Output にある。確定部分だけで一致すれば
// search は None。それ以外は次に照合を始める位置を、検索語の長さだけ戻しておく。
#[derive(Clone, Copy)]
struct SplitLine {
    start: usize,
    search: Option<usize>,
}

// 折り返しの続きが始まる表示行と、元の出力でのバイト位置。
struct Continuation {
    row: isize,
    byte: usize,
}

#[cfg(test)]
mod tests;
