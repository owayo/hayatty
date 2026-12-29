//! OSC 133 の印を画面の座標から論理行に変換する。本文は端末の既存の履歴だけに残す。打ったコマンドは、
//! そこからそのまま取り出せないときだけ別に持つ。
use crate::style::{Color, attr};
use crate::{Cell, OSC_MAX_BYTES, RowMeta, Terminal, TextPos, row_flag};
use std::{collections::VecDeque, ops::Range, sync::Arc};

mod typed;

/// 端末ごとに持つ、打ったコマンドの合計の上限。1 件の長さは OSC の上限（4 KiB）に合わせる。
const TYPED_MAX_BYTES: usize = 64 * 1024;
/// 打ったコマンドを読み取るために、画面から取り出す長さの上限。
const SCREEN_MAX_BYTES: usize = 64 * 1024;
/// 描き直したプロンプトの後ろで、画面と照らし合わせる回数の上限。
const FIND_MAX_TRIES: usize = 4;

#[derive(Clone, Debug)]
pub struct CommandBlock {
    pub prompt: TextPos,
    pub input: TextPos,
    pub output: TextPos,
    pub end: Option<TextPos>,
    pub status: Option<i32>,
    pub cwd: String,
    /// 打ったコマンド。画面から取り出した文字列と同じなら持たない。
    pub command: Option<Arc<str>>,
}
#[derive(Default)]
pub(crate) struct Commands {
    prompt: Option<TextPos>,
    input: Option<TextPos>,
    /// 入力の始まりの列と、その右側に打つ前からあった文字の列の範囲。
    column: usize,
    right: Range<usize>,
    /// 実行しないうちに次の `133;A` が届いたときの、前のプロンプトの始まり。
    previous: Option<TextPos>,
    /// プロンプトを出した後で、画面のどこから下が消されたか。
    erased: Option<TextPos>,
    /// 画面の全体が消されて、打った文字も見えなくなったか。
    cleared: bool,
    /// 3J と続く 2J で履歴を作り直さない。次のプロンプトで解除する。
    pub(crate) history_cleared: bool,
    /// 実行中の出力開始からカーソルが達した最上行。実行中でなければ 0。
    highest_row: u16,
    /// 主画面で出力の始まりより前へ戻った。次の印の位置で描き直しかを判定する。
    rewound: bool,
    cwd: String,
    blocks: VecDeque<CommandBlock>,
    generation: u64,
    /// 画面と一緒に始まりが消えて動かした記録の、元と先のプロンプトの位置。
    moved: Option<(TextPos, TextPos)>,
}

/// 打ったコマンドの始まりと、`CommandBlock::command` に持つ文字列。
type Typed = (TextPos, Option<Arc<str>>);

impl Commands {
    fn watch_output(&mut self, row: usize) {
        self.highest_row = row as u16;
        self.rewound = false;
    }

    /// `133;B` の後でプロンプトを描き直したときの、描き直した位置。
    fn redrawn(&self) -> Option<TextPos> {
        let input = self.input?;
        // 履歴に移した場合、描き直した位置は以前の入力よりも後になる。
        self.erased.filter(|&erased| self.cleared || erased < input)
    }

    /// 133;C で prompt は取り出され、次の 133;A まで空になる。
    pub(crate) fn prompt_line(&self) -> Option<u64> {
        let prompt = self.prompt?;
        if self.history_cleared {
            return None;
        }
        Some(self.input.unwrap_or(prompt).line)
    }

    /// `at` から先に、コマンドの出力ではない文字を書く前に呼ぶ。画面を消しても記録は元の行を指すので、
    /// `at` より先の範囲を切り詰め、出力が `at` より先で始まる記録は捨てる。画面を消してから何も
    /// 出さなかったコマンドも、`at` より前には何も残っていないので捨てる。
    pub(crate) fn end_before(&mut self, at: TextPos) {
        let gone = |b: &CommandBlock| b.output > at || b.prompt >= at;
        while self.blocks.back().is_some_and(gone) {
            self.blocks.pop_back();
        }
        // 記録を足す前にも呼ぶので、範囲は重ならない。それより前の記録は、`at` までに終わっている。
        if let Some(b) = self.blocks.back_mut() {
            b.end = b.end.map(|end| end.min(at));
        }
    }

    /// 打ったコマンドの合計が上限を超えたら、古いものから捨てる。捨てたものは画面から取り出す。
    fn limit_typed(&mut self) {
        let mut bytes = 0;
        for b in self.blocks.iter_mut().rev() {
            bytes += b.command.as_ref().map_or(0, |s| s.len());
            if bytes > TYPED_MAX_BYTES {
                b.command = None;
            }
        }
    }
}

fn decode_cwd(info: &str) -> Option<String> {
    // zsh sends a literal path. Only the explicit PowerShell format escapes '%'.
    let path = if let Some(path) = info.strip_prefix("cwd=") {
        path.to_owned()
    } else {
        let encoded = info.strip_prefix("cwd-uri=")?;
        percent_decode(encoded)?
    };
    (!path.chars().any(char::is_control)).then_some(path)
}

pub(crate) fn percent_decode(encoded: &str) -> Option<String> {
    let mut bytes = encoded.bytes();
    let mut decoded = Vec::with_capacity(encoded.len());
    while let Some(byte) = bytes.next() {
        decoded.push(if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            (high * 16 + low) as u8
        } else {
            byte
        });
    }
    String::from_utf8(decoded).ok()
}

impl Terminal {
    pub fn commands(&self) -> &VecDeque<CommandBlock> {
        &self.commands.blocks
    }
    pub fn shell_directory(&self) -> (&str, u64) {
        (&self.commands.cwd, self.commands.generation)
    }
    /// 次の文字が入る位置。右端まで書いて折り返しを保留している間は、最後の文字の次を返す。
    pub fn cursor_position(&self) -> TextPos {
        self.text_pos_of(self.row, self.next_col())
    }

    fn next_col(&self) -> usize {
        self.col + usize::from(self.pending_wrap())
    }

    /// 画面の `row` 行目から下を、行頭から消した。`all` は、画面の全体を消す指示だったか。
    ///
    /// zsh は、プロンプトを描く前に、その始まりから下を消す。描き直すときは `133;A` を送らず、
    /// `PROMPT` を差し替えていれば `133;B` も送らないので、消した位置を覚えておく。
    pub(crate) fn rows_erased(&mut self, row: usize, all: bool) {
        let Some(marked) = self.commands.prompt.filter(|_| !self.alternate_screen()) else {
            return;
        };
        // 改行で終わらない出力の後ろに `133;A` が届いてから、行頭へ戻ってプロンプトを描く。その行は、
        // 上の行の続きではなくなる。
        if self.commands.input.is_none() && self.text_pos_of(row, 0) < marked {
            self.begin_line_at(row);
            self.commands.prompt = Some(self.text_pos_of(row, 0));
        }
        self.commands.cleared |= all;
        // 描き直したプロンプトの下に続きの行を描くときにも、そこから下を消す。
        if all || self.commands.redrawn().is_none() {
            self.commands.erased = Some(self.text_pos_of(row, 0));
        }
    }

    /// ConPTY は画面消去を各行の上書きに変えることがある。最初に入力まで戻ったときだけ、
    /// 上書きされる前に控える。スクロールすると、同じ行番号でも出力の途中を指すので照合する。
    #[inline]
    pub(crate) fn note_command_row(&mut self, row: usize) {
        if row >= usize::from(self.commands.highest_row) || self.alternate_screen() {
            return;
        }
        self.commands.highest_row = row as u16;
        if !self.commands.rewound {
            self.commands.rewound = self.keep_command(row);
        }
    }

    /// 実行中のコマンドの文字が画面の `row` 行目以降にあれば、消える前に控える。
    /// 真を返し、実際に消えたと分かったら `restart_output` を呼ぶ。
    pub(crate) fn keep_command(&mut self, row: usize) -> bool {
        let running = self.commands.blocks.back().filter(|b| b.end.is_none());
        let Some(b) = running.filter(|_| !self.alternate_screen()) else {
            return false;
        };
        let (input, output, unknown) = (b.input, b.output, b.command.is_none());
        if output <= self.text_pos_of(row, 0) {
            return false;
        }
        if unknown
            && let Some(text) =
                self.extract_text_bounded(input, output, SCREEN_MAX_BYTES, usize::MAX)
            && !text.is_empty()
        {
            let text = text.strip_suffix('\n').unwrap_or(&text);
            self.commands.blocks.back_mut().unwrap().command = Some(text.into());
            self.commands.limit_typed();
        }
        true
    }

    /// 実行中のコマンドの出力を、消した行の頭から始め直す。そのままだと、次のプロンプトよりも先を
    /// 指した記録が捨てられて、前のコマンドが新しい出力まで含んでしまう。
    pub(crate) fn restart_output(&mut self, row: usize) {
        self.begin_line_at(row);
        let at = self.text_pos_of(row, 0);
        let c = &mut self.commands;
        let Some(mut b) = c.blocks.pop_back() else {
            return;
        };
        c.watch_output(row);
        // 前のコマンドの出力も、ここから先には残っていない。
        c.end_before(at);
        let prompt = b.prompt;
        (b.prompt, b.input, b.output) = (prompt.min(at), b.input.min(at), at);
        if b.prompt != prompt {
            let first = c.moved.filter(|&(_, to)| to == prompt);
            c.moved = Some((first.map_or(prompt, |(from, _)| from), b.prompt));
        }
        c.blocks.push_back(b);
    }

    /// 前に呼んでから、画面を消したために動いた記録の、元と先の `CommandBlock::prompt`。
    pub fn take_moved_command(&mut self) -> Option<(TextPos, TextPos)> {
        self.commands.moved.take()
    }

    /// `at` に `133;B` が届いたプロンプトの始まり。
    fn prompt_start(&self, at: TextPos) -> Option<TextPos> {
        let c = &self.commands;
        let marked = c.prompt?;
        let erased = c.erased.map(|erased| match c.input {
            // 同じプロンプトをもう一度描いた。`133;A` は古い位置を指している。
            Some(_) => erased,
            // テーマが、プロンプトの途中の行から下を消すこともある。
            None => erased.min(marked),
        });
        // OS 標準の ConPTY は、カーソルの移動を次の文字と一緒に送る。同じ場所に描き直すプロンプトの
        // `133;A` は移動の前に届き、`at` より後ろを指すので、前のプロンプトの始まりを使う。
        [erased, Some(marked), c.previous]
            .into_iter()
            .flatten()
            .find(|&start| start <= at)
            .or_else(|| Some(self.text_pos_of(self.row, 0)))
    }

    /// `at` に `133;C` が届いたコマンドの記録を作る。打った文字の始まりが分からなくても、出力の範囲は
    /// 記録する。
    fn started_command(&mut self, info: &str, at: TextPos) -> Option<CommandBlock> {
        let c = &mut self.commands;
        let redrawn = c.redrawn();
        let cleared = std::mem::take(&mut c.cleared);
        c.erased = None;
        let (prompt, input) = (c.prompt.take(), c.input.take());
        let (prompt, input) = (prompt?, input?);
        let command = info
            .split(';')
            .find_map(|field| field.strip_prefix("cmdline_url="))
            .and_then(percent_decode);
        if input == at && command.is_none() {
            return None;
        }
        let redrawn = redrawn.or((input > at).then_some(prompt));
        let mut block = CommandBlock {
            prompt: redrawn.unwrap_or(prompt).min(at),
            input: input.min(at),
            output: at,
            end: None,
            status: None,
            cwd: c.cwd.clone(),
            command: None,
        };
        let Some(command) = command else {
            return Some(block);
        };
        let (column, right) = (c.column, c.right.clone());
        let marked = self.typed_command(&command, block.input, at, column, right);
        (block.input, block.command) = if redrawn.is_none() {
            marked.unwrap_or_else(|| {
                let screen =
                    self.extract_text_bounded(block.input, at, SCREEN_MAX_BYTES, usize::MAX);
                let expanded = screen
                    .and_then(|s| typed::expanded(&command, &s, self.cols, self.modes.graphemes));
                (block.input, expanded.map(|_| command.into()))
            })
        } else {
            // 見つからなければ、打った文字の一部をコマンドとして残さないように、空にする。
            let partial = cleared || block.prompt < self.hist.first_pos();
            self.find_command(&command, block.prompt, at, marked, partial)
                .unwrap_or((at, None))
        };
        Some(block)
    }

    /// `133;C` に付いた `command` を、`input` からの画面と照らし合わせる。合わなければ `None`。画面から
    /// 取り出せば済むときは、文字列を持たない。
    ///
    /// `column` は `input` の列、`right` はその右側に打つ前からあった文字の列の範囲。
    fn typed_command(
        &mut self,
        command: &str,
        input: TextPos,
        at: TextPos,
        column: usize,
        right: Range<usize>,
    ) -> Option<Typed> {
        let (cols, graphemes) = (self.cols, self.modes.graphemes);
        let screen = self.extract_text_bounded(input, at, SCREEN_MAX_BYTES, usize::MAX)?;
        let screen = screen.strip_suffix('\n').unwrap_or(&screen);
        let typed =
            typed::read(command, screen, column, cols, right.clone(), graphemes).or_else(|| {
                command.contains('\n').then_some(())?;
                let rows = self.text_split_at_blanks(input, at)?;
                typed::read(command, &rows, column, cols, right, graphemes)
            })?;
        let differs = typed != screen && typed.len() <= OSC_MAX_BYTES;
        Some((input, differs.then(|| typed.into())))
    }

    /// `start` から `end` までの文字を取り出す。画面で折り返した行も、右端が空白ならそこで分ける。
    ///
    /// PSReadLine は、表示した文字を消すときに同じ数の空白を書く。空白が右端を越えると、別々の行が
    /// つながる。
    fn text_split_at_blanks(&mut self, start: TextPos, end: TextPos) -> Option<String> {
        let rows: Vec<_> = self
            .row_starts()
            .filter(|&r| start < r && r < end)
            .collect();
        let (mut text, mut from) = (String::new(), start);
        for to in rows.into_iter().chain([end]) {
            text += &self.extract_text_bounded(from, to, SCREEN_MAX_BYTES, usize::MAX)?;
            let continued = to.cell > 0 || self.line_continues_previous(to.line);
            if continued && text.ends_with(' ') {
                text.push('\n');
            }
            from = to;
        }
        Some(text)
    }

    /// 画面の `row` 行目から下にある、空白だけの行を、何も書かれていない状態に戻す。見た目は変わらない。
    ///
    /// 出力が始まる前にあるのは、シェルの行編集が文字を消した跡である。残すと、その上に書いた出力の
    /// 後ろに、空白が付く。
    fn forget_blank_rows(&mut self, row: usize) {
        const SHOWN: u16 = attr::UNDERLINE | attr::REVERSE | attr::STRIKE | attr::OVERLINE;
        for row in row..self.rows {
            let phys = self.phys(row);
            let start = phys * self.cols;
            let cells = start..start + usize::from(self.meta[phys].hw);
            let blank = |&cell: &Cell| {
                let style = self.style_of(cell);
                (cell.is_unwritten() || cell.codepoint() == 0x20 && !cell.is_cluster())
                    && (style.bg, style.link, style.attrs & SHOWN) == (Color::DEFAULT, 0, 0)
            };
            if !cells.is_empty() && self.cells[cells.clone()].iter().all(blank) {
                self.styles_seen.lost += cells.len();
                self.cells[cells].fill(Cell::EMPTY);
                let flags = self.meta[phys].flags & row_flag::DIRTY;
                self.meta[phys] = RowMeta {
                    flags,
                    ..RowMeta::default()
                };
            }
        }
    }

    /// `prompt` から描き直したプロンプトの後ろで、`command` を探す。
    ///
    /// `marked` は、描き直す前の `133;B` の位置で合ったもの。シェルのフックが、そこに同じコマンドを
    /// 表示していることもあるので、見つからないときにだけ使う。
    fn find_command(
        &mut self,
        command: &str,
        prompt: TextPos,
        at: TextPos,
        marked: Option<Typed>,
        partial: bool,
    ) -> Option<Typed> {
        // 履歴を消した後は、残っている所から数える。
        let prompt = prompt.max(self.hist.first_pos());
        let screen = self.extract_text_bounded(prompt, at, SCREEN_MAX_BYTES, usize::MAX)?;
        let mut starts = typed::starts(command, &screen).take(FIND_MAX_TRIES);
        let found = starts.find_map(|(row, bytes)| {
            let row = self.text_line_after(prompt, row);
            let (input, column) = self.text_pos_after(row, bytes)?;
            self.typed_command(command, input, at, column, 0..0)
        });
        // 打った文字と合わなければ、描き直していないときと同じように、展開したコマンドを探すか、画面の
        // まま取り出す。画面か履歴を消した後は、残っているのが途中からかもしれない。
        found.or(marked).or_else(|| {
            let expanded = typed::expanded(command, &screen, self.cols, self.modes.graphemes);
            let typing = typed::typing(&screen).filter(|_| !partial);
            let (row, bytes) = typing.or(expanded.map(|row| (row, 0)))?;
            let row = self.text_line_after(prompt, row);
            let input = self.text_pos_after(row, bytes)?.0;
            Some((input, expanded.map(|_| command.into())))
        })
    }

    /// `prompt` から、改行を `count` 個挟んだ行の始まり。長すぎて区切った所は、改行に数えない。
    ///
    /// `prompt` は行頭にある。長い行の続きなら、セルの番号は 0 から始まらない。
    fn text_line_after(&mut self, prompt: TextPos, count: usize) -> TextPos {
        let mut pos = prompt;
        for _ in 0..count {
            pos = TextPos {
                line: pos.line + 1,
                cell: 0,
            };
            while self.line_continues_previous(pos.line) {
                pos.line += 1;
            }
        }
        pos
    }

    /// `start` から、改行を挟まずに続く文字を `bytes` バイトぶん進んだ位置と、進んだセル数。
    fn text_pos_after(&mut self, start: TextPos, mut bytes: usize) -> Option<(TextPos, usize)> {
        let (mut pos, mut passed) = (start, 0);
        loop {
            let first = self.hist.first_cell(pos.line);
            let cell = self.with_logical_line(pos.line, |text, _, clusters| {
                let mut cell = first;
                for (unit, width) in clusters.cells(text) {
                    if cell >= pos.cell {
                        if bytes == 0 {
                            break;
                        }
                        bytes = bytes.checked_sub(unit.len())?;
                    }
                    cell += u32::from(width);
                }
                Some(cell.max(pos.cell))
            })??;
            passed += (cell - pos.cell) as usize;
            if bytes == 0 {
                return Some((TextPos { cell, ..pos }, passed));
            }
            // 長すぎて区切った行なら、続きから数える。
            pos = TextPos {
                line: pos.line + 1,
                cell: 0,
            };
            if !self.line_continues_previous(pos.line) {
                return None;
            }
        }
    }

    /// カーソルの右側に書いてある文字の列の範囲。間の空白は含めない。
    fn text_right_of_cursor(&self) -> Range<usize> {
        let (row, col) = (self.cur_phys * self.cols, self.next_col());
        let gap = self.cells[row + col..row + self.cols]
            .iter()
            .take_while(|c| c.is_unwritten() || (c.codepoint() == 0x20 && !c.is_cluster()))
            .count();
        col + gap..self.cols
    }

    pub(crate) fn shell_mark(&mut self, data: &[u8]) -> bool {
        // 画像を送っていたアプリが途中で終わり、シェルへ戻った。
        if matches!(data, [b'A' | b'D', ..]) {
            self.cancel_image_transfer();
        }
        if self.alternate_screen() {
            return false;
        }
        let Ok(text) = std::str::from_utf8(data) else {
            return false;
        };
        let (mark, info) = text.split_once(';').unwrap_or((text, ""));
        // zsh の連携は `D;%?` をプロンプトの変数に入れている。`env` などがその値をそのまま書いても、
        // コマンドは終わっていない。
        if mark == "D" && info.starts_with('%') {
            return false;
        }
        if matches!(mark, "A" | "D") {
            self.pext.progress = None;
            self.end_programs();
        }
        // プロンプトと出力は、行頭から始まるなら、上の行の続きではない。zsh は、改行で終わらない出力の
        // 後ろを空白で埋めて、折り返して次の行へ移る。
        if matches!(mark, "A" | "C") && self.next_col() == 0 {
            self.begin_line_at(self.row);
        }
        if mark == "C" {
            self.forget_blank_rows(self.row + usize::from(self.next_col() > 0));
        }
        let mut at = self.cursor_position();
        if matches!(mark, "A" | "D") {
            // カーソルが一時的に戻っただけなら、記録の始まりは変えない。
            if self.commands.rewound
                && self
                    .commands
                    .blocks
                    .back()
                    .is_some_and(|b| b.end.is_none() && at < b.output)
            {
                self.restart_output(usize::from(self.commands.highest_row).min(self.row));
                at = self.cursor_position();
            }
            self.commands.watch_output(0);
        }
        let first = self.history().first_pos();
        let c = &mut self.commands;
        while c
            .blocks
            .front()
            .is_some_and(|b| b.end.is_some_and(|end| end <= first))
        {
            c.blocks.pop_front();
        }
        if matches!(mark, "A" | "D")
            && let Some(b) = c.blocks.back_mut()
            && b.end.is_none()
        {
            b.end = Some(at.max(b.output));
            if mark == "D" {
                b.status = info.split(';').next().and_then(|n| n.parse().ok());
            }
        }
        match mark {
            "A" => {
                if let Some(path) = decode_cwd(info) {
                    self.pext.directory_changed |= self.pext.directory.take().is_some();
                    c.cwd = path;
                }
                c.generation = c.generation.wrapping_add(1);
                c.history_cleared = false;
                c.previous = c.prompt.replace(at);
                c.input = None;
            }
            "B" => {
                let prompt = self.prompt_start(at);
                let (column, right) = (self.next_col(), self.text_right_of_cursor());
                let c = &mut self.commands;
                if let Some(prompt) = prompt {
                    // 画面を消して描き直すと、前のコマンドの出力は、ここから先には残っていない。
                    c.end_before(prompt);
                }
                c.history_cleared = false;
                (c.prompt, c.input) = (prompt, Some(at));
                (c.column, c.right) = (column, right);
                (c.previous, c.erased, c.cleared) = (None, None, false);
            }
            "C" => {
                if let Some(block) = self.started_command(info, at) {
                    let c = &mut self.commands;
                    c.end_before(block.prompt);
                    if c.blocks.len() >= 1024 {
                        c.blocks.pop_front();
                    }
                    c.watch_output(self.row);
                    c.blocks.push_back(block);
                    c.limit_typed();
                }
            }
            "D" => {}
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn escaped_shell_directory_preserves_windows_paths_and_literal_percent() {
        let mut t = Terminal::new(80, 2, Default::default());
        let path = r"C:\日本語 & 100%;%20";
        for b in b"\x1b]133;A;cwd-uri=C%3A%5C%E6%97%A5%E6%9C%AC%E8%AA%9E%20%26%20100%25%3B%2520\x07"
        {
            t.feed(&[*b]);
        }
        assert_eq!(t.shell_directory(), (path, 1));
        for invalid in ["%", "%G0", "%ff", "%00", "%1b"] {
            t.feed(format!("\x1b]133;A;cwd-uri=lost{invalid}\x07").as_bytes());
            assert_eq!(t.shell_directory().0, path);
        }
        t.feed(b"\x1b]133;A;cwd=/tmp/%20\x07");
        assert_eq!(t.shell_directory().0, "/tmp/%20");
    }

    #[test]
    fn marks_at_the_right_edge_include_the_last_character() {
        for output in ["1234567890", "日本語日本", "12345678901234567890"] {
            for (prompt, command) in [("$ ", "run"), ("12345678$ ", "run"), ("$ ", "run 1234")] {
                let mut t = Terminal::new(10, 8, Default::default());
                t.feed(format!("\x1b]133;A\x07{prompt}\x1b]133;B\x07{command}").as_bytes());
                t.feed(format!("\r\n\x1b]133;C\x07{output}").as_bytes());
                assert!(t.pending_wrap());
                let running = t.cursor_position();
                t.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07next\r\n\x1b]133;C\x07");
                let [first, second] = [0, 1].map(|i| t.commands()[i].clone());
                assert_eq!(first.end, Some(running));
                let mut read = |from, to| t.extract_text(from, to);
                assert_eq!(read(first.prompt, first.input), prompt);
                assert_eq!(read(first.input, first.output).trim_end(), command);
                assert_eq!(read(first.output, running), output);
                assert_eq!(read(second.prompt, second.input), "$ ");
                assert_eq!(read(second.input, second.output), "next\n");
            }
        }
    }

    /// 実行中のコマンドの始まりが消えたときだけ、記録を動かす。
    #[test]
    fn erasing_moves_only_a_running_command_whose_start_is_gone() {
        let run = |erase: &str| {
            let mut t = Terminal::new(20, 6, Default::default());
            t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07old\r\n\x1b]133;C\x07out\r\n\x1b]133;D;0\x07");
            t.feed(b"\x1b]133;A\x07~/dir\r\n$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
            let before = t.commands().back().unwrap().clone();
            t.feed(erase.as_bytes());
            let after = t.commands().back().unwrap().clone();
            let moved = t.take_moved_command();
            assert_eq!(moved.is_some(), before.prompt != after.prompt, "{erase:?}");
            assert!(t.take_moved_command().is_none());
            (t, before, after)
        };
        let positions = |b: &CommandBlock| (b.prompt, b.input, b.output);
        // 出力の最初の行から下、代替画面、画面を履歴へ送る消し方では、打った文字が残る。
        for erase in ["\x1b[J", "\x1b[?1049h\x1b[H\x1b[2J\x1b[?1049l", "\x1b[22J"] {
            let (mut t, before, after) = run(erase);
            assert_eq!(positions(&before), positions(&after), "{erase:?}");
            assert!(after.command.is_none());
            assert_eq!(t.extract_text(after.input, after.output), "run\n");
        }
        // 打った行だけが消えたら、上に残っているプロンプトは動かさない。
        let (t, before, after) = run("\x1b[A\x1b[J");
        assert_eq!(after.prompt, before.prompt);
        assert_eq!(after.output, t.text_pos_of(3, 0));
        assert_eq!(after.command.as_deref(), Some("run"));
        // 全部が消えたら、消した行の頭から始め直す。前の記録は残らない。
        for erase in ["\x1b[H\x1b[J", "\x1b[2J\x1b[H", "\x1b[H\x1b[2J\x1b[3J"] {
            let (mut t, _, after) = run(erase);
            let top = t.text_pos_of(0, 0);
            assert_eq!(positions(&after), (top, top, top), "{erase:?}");
            assert_eq!(after.command.as_deref(), Some("run"));
            assert_eq!(t.commands().len(), 1);
            // もう一度消しても、同じ所から始まる。
            t.feed(b"one\r\ntwo\r\n\x1b[H\x1b[2J");
            assert_eq!(positions(t.commands().back().unwrap()), (top, top, top));
            // 何も出さずに終われば、次のプロンプトに記録を残さない。
            t.feed(b"\x1b[H\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07");
            assert!(t.commands().is_empty(), "{erase:?}");
        }
    }

    #[test]
    fn a_console_repaint_keeps_the_command_output_and_exit_status() {
        let mut blanks = String::new();
        for row in 1..=12 {
            blanks += &format!("\x1b[{row};1H{}", " ".repeat(24));
        }
        // 行ごとに空白を書く場合、行を消す場合、出力を直接描き直す場合。
        for repaint in [
            blanks,
            format!("\x1b[H{}\x1b[K", "\x1b[K\r\n".repeat(11)),
            String::new(),
        ] {
            let mut t = Terminal::new(24, 12, Default::default());
            t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07seq old\r\n\x1b]133;C\x07");
            t.feed("old\r\n".repeat(60).as_bytes());
            t.feed(
                b"\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07clear; make test\r\n\x1b]133;C\x07",
            );
            let prompt = t.commands().back().unwrap().prompt;
            t.feed(repaint.as_bytes());
            assert!(t.take_moved_command().is_none());
            t.feed(
                b"\x1b[Hone\x1b[K\r\ntwo\x1b[K\r\n\x1b]133;D;1\x07\x1b]133;A\x07$ \x1b]133;B\x07",
            );
            let b = t.commands().back().unwrap().clone();
            assert_eq!(b.status, Some(1));
            assert_eq!(copied(&mut t, &b), ["", "clear; make test", "one\ntwo\n"]);
            assert_eq!(t.take_moved_command(), Some((prompt, t.text_pos_of(0, 0))));
            assert_eq!(t.commands()[0].end, Some(b.prompt));
        }
    }

    #[test]
    fn a_prompt_without_an_exit_mark_can_end_a_repaint_above_the_old_output() {
        let mut t = Terminal::new(24, 8, Default::default());
        t.feed(b"keep\r\nold\r\nold\r\nold\r\n\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
        t.feed(b"\x1b[2A\x1b[2Anew\r\n\x1b]133;A\x07$ \x1b]133;B\x07");
        let b = t.commands().back().unwrap().clone();
        assert_eq!(b.output, t.text_pos_of(1, 0));
        assert_eq!(copied(&mut t, &b), ["", "run", "new\n"]);
        assert_eq!(t.row_text(0), "keep");
    }

    #[test]
    fn a_temporary_move_above_output_does_not_restart_it() {
        let mut t = Terminal::new(24, 8, Default::default());
        t.feed(b"old\r\n\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
        t.feed(b"one\r\n\x1b[H\x1b[4;1Htwo\r\n\x1b]133;D;0\x07");
        let b = t.commands().back().unwrap().clone();
        assert_eq!(b.output, t.text_pos_of(2, 0));
        assert_eq!(copied(&mut t, &b), ["$ ", "run", "one\ntwo\n"]);
        assert!(t.take_moved_command().is_none());
    }

    #[test]
    fn moving_inside_output_or_on_the_alternate_screen_does_not_move_a_command() {
        let mut t = Terminal::new(24, 8, Default::default());
        t.feed(b"old\r\n\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07");
        t.feed(b"10%\r\n\x1b[A20%\r\n\x1b[?1049h\x1b[Hhidden\x1b[?1049l");
        t.feed(b"\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07");
        let b = t.commands().back().unwrap().clone();
        assert!(b.command.is_none());
        assert_eq!(copied(&mut t, &b), ["$ ", "run", "20%\n"]);
        t.feed(b"\x1b[H\x1b[2J");
        assert!(t.take_moved_command().is_none());
    }

    #[test]
    fn marks_span_wraps_and_scrollback_without_capturing_alternate_screen() {
        let mut t = Terminal::new(12, 3, Default::default());
        for b in "\x1b]133;A;cwd=/tmp/試験\x07$ \x1b]133;B\x07echo 日本語の出力\r\n\x1b]133;C\x07ok\r\n\x1b[?1049h\x1b]133;A\x07hidden\x1b[?1049lerror\r\n\x1b]133;D;7\x1b\\$ ".bytes(){
            t.feed(&[b]);
        }
        let b = t.commands()[0].clone();
        assert_eq!(b.status, Some(7));
        assert_eq!(b.cwd, "/tmp/試験");
        assert_eq!(
            t.extract_text(b.input, b.output).trim_end(),
            "echo 日本語の出力"
        );
        assert_eq!(
            t.extract_text(b.output, b.end.unwrap()).trim_end(),
            "ok\nerror"
        );
        t.feed(b"\x1bc");
        assert!(t.commands().is_empty());
    }

    #[test]
    fn a_mark_that_the_shell_has_not_expanded_does_not_end_a_command() {
        let mut t = Terminal::new(40, 4, Default::default());
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07env\r\n\x1b]133;C\x07a=\x1b]133;D;%?\x07b\r\n");
        assert!(t.commands()[0].end.is_none());
        t.feed(b"\x1b]133;D;5\x07");
        let b = t.commands()[0].clone();
        assert_eq!(b.status, Some(5));
        assert_eq!(t.extract_text(b.output, b.end.unwrap()).trim_end(), "a=b");
    }

    #[test]
    fn a_part_of_a_command_is_not_taken_for_another_one_after_erasing_the_history() {
        // 描き直したプロンプトは折り返して、`$ ls` だけが画面に残る。
        for erase in [false, true] {
            let mut t = Terminal::new(16, 2, Default::default());
            t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07\r\x1b[J$ echo 12345678 $ ls\r\n");
            assert_eq!(t.row_text(0), "$ ls");
            if erase {
                t.feed(b"\x1b[3J");
            }
            t.feed(b"\x1b]133;C;cmdline_url=echo%2012345678%20%24%20ls\x07");
            let block = t.commands()[0].clone();
            let copied = t.extract_text(block.input, block.output);
            let expected = ["echo 12345678 $ ls\n", ""][usize::from(erase)];
            assert_eq!(copied, expected);
        }
    }

    #[test]
    fn an_expanded_command_is_found_after_erasing_the_history() {
        // 描き直したプロンプトの 1 行目は、履歴へ移ってから消える。
        for erase in ["", "\x1b[3J"] {
            let mut t = Terminal::new(16, 3, Default::default());
            t.feed(b"\x1b]133;A\x07~/x\r\n$ \x1b]133;B\x07\x1b[A\r\x1b[J~/x\r\n$ !!\r\nls\r\n");
            t.feed(erase.as_bytes());
            t.feed(b"\x1b]133;C;cmdline_url=ls\x07");
            let block = &t.commands()[0];
            assert_eq!(block.command.as_deref(), Some("ls"));
            assert_eq!((block.input.line, block.input.cell), (2, 0), "{erase:?}");
        }
    }

    #[test]
    fn a_command_that_ended_where_the_history_was_cut_is_forgotten() {
        let mut t = Terminal::new(10, 3, Default::default());
        let output = "x".repeat(10);
        t.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07{output}").as_bytes());
        // 改行を挟まずに続いた文字だけが、画面に残る。
        t.feed(b"\x1b]133;D;0\x07Z\r\n\r\n\x1b[3J");
        assert_eq!(t.row_text(0), "Z");
        t.feed(b"\x1b]133;A\x07");
        assert!(t.commands().is_empty());
    }

    #[test]
    fn typed_text_is_counted_from_what_is_left_of_a_line() {
        let mut t = Terminal::new(10, 3, Default::default());
        t.feed("あいう abc".repeat(6).as_bytes());
        let start = t.text_pos_of(0, 0);
        assert!(start.cell > 0);
        let found =
            |t: &mut Terminal| [0, 3, 9, 10, 13, 22].map(|bytes| t.text_pos_after(start, bytes));
        let expected = found(&mut t);
        assert!(expected.iter().flatten().count() > 3);
        t.feed(b"\x1b[3J");
        assert_eq!(t.history().line_count(), 0);
        assert_eq!(found(&mut t), expected);
    }

    #[test]
    fn positions_in_the_copied_text_pass_over_the_splits_of_a_long_line() {
        use crate::history::MAX_LINE_CELLS;
        let limit = MAX_LINE_CELLS as usize / 80 * 80;
        let mut t = Terminal::new(80, 24, Default::default());
        t.feed(format!("ab\r\n{}日本\r\nend\r\nlast", "x".repeat(limit)).as_bytes());
        let first = TextPos { line: 0, cell: 1 };
        // 2 行目は 2 つの番号に分かれている。改行だけを数える。
        let lines = [(0, 1), (1, 0), (3, 0), (4, 0)];
        for (count, (line, cell)) in lines.into_iter().enumerate() {
            assert_eq!(t.text_line_after(first, count), TextPos { line, cell });
        }
        let long = t.text_line_after(first, 1);
        for (bytes, line, cell, passed) in [
            (0, 1, 0, 0),
            (limit - 1, 1, limit - 1, limit - 1),
            // 区切りの所は、前の行の終わりとして数える。
            (limit, 1, limit, limit),
            (limit + 3, 2, 2, limit + 2),
            (limit + 6, 2, 4, limit + 4),
        ] {
            let cell = cell as u32;
            let found = t.text_pos_after(long, bytes);
            assert_eq!(found, Some((TextPos { line, cell }, passed)), "{bytes}");
        }
        // 文字の途中と、改行の先には進めない。
        for bytes in [limit + 1, limit + 7] {
            assert_eq!(t.text_pos_after(long, bytes), None, "{bytes}");
        }
        assert_eq!(t.extract_text(long, t.cursor_position()).lines().count(), 3);
    }

    // 右側に `1 I` を出す zsh で `lines` を打ったときの出力。右側は、入力を待つ前に書いてある。
    fn type_in_zsh(t: &mut Terminal, lines: &[&str]) {
        let (right, back) = (t.cols() - 6, t.cols() - 3);
        let typed = lines.join("\r\r\n\r\x1b[Jfor> \x1b[K");
        t.feed(
            format!(
                "\x1b]133;A;cwd=/\x07$ \x1b]133;B\x07\x1b[K\x1b[{right}C1 I\x1b[{back}D{typed}\r\r\n"
            )
            .as_bytes(),
        );
    }

    fn encode(command: &str) -> String {
        let escape = |b: u8| match b {
            b'a'..=b'z' => char::from(b).to_string(),
            _ => format!("%{b:02X}"),
        };
        command.bytes().map(escape).collect()
    }

    fn typed(t: &Terminal) -> Option<&str> {
        t.commands().back().unwrap().command.as_deref()
    }

    #[test]
    fn a_command_is_kept_only_if_the_screen_does_not_show_it_alone() {
        let command = "echo 日本語の長いコマンド";
        let url = encode(command);
        let expected = Some(command);
        for (info, kept) in [
            (format!(";cmdline_url={url}"), expected),
            (format!(";aid=1;cmdline_url={url};k=v"), expected),
            (String::new(), None),
            (format!(";cmdline={url}"), None),
            (format!(";cmdline_url={url}%"), None),
            (format!(";cmdline_url={url}%ff"), None),
            (format!(";cmdline_url={url}%00"), None),
            (format!(";cmdline_url={}", encode("rm x")), None),
        ] {
            let mut t = Terminal::new(40, 5, Default::default());
            type_in_zsh(&mut t, &[command]);
            t.feed(format!("\x1b]133;C{info}\x07").as_bytes());
            assert_eq!(typed(&t), kept, "{info}");
        }
        // 右側のプロンプトが無ければ、折り返しても画面から取り出せる。
        for cols in [80, 12, 11] {
            let mut t = Terminal::new(cols, 5, Default::default());
            t.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07{command}\r\n").as_bytes());
            t.feed(format!("\x1b]133;C;cmdline_url={url}\x07").as_bytes());
            assert_eq!(typed(&t), None);
            let b = t.commands()[0].clone();
            assert_eq!(t.extract_text(b.input, b.output), format!("{command}\n"));
        }
        // zsh は、右端に入り切らない全角文字の前に空白を書いて折り返す。
        let mut t = Terminal::new(12, 5, Default::default());
        let shown = command.replace("日本", "日本 ");
        t.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07{shown}\r\n").as_bytes());
        t.feed(format!("\x1b]133;C;cmdline_url={url}\x07").as_bytes());
        assert_eq!(typed(&t), expected);
    }

    #[test]
    fn a_pasted_line_that_fills_the_width_ends_where_it_was_typed() {
        // zsh は、右端まで書いた後に空白を 1 つ書いて折り返し、次の行へ移る。
        for full in ["x".repeat(20), "日本".repeat(5)] {
            let command = format!("echo a\n{full}\n  b");
            let mut t = Terminal::new(20, 8, Default::default());
            t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07\x1b[K\x1b[14C1 I\x1b[17Decho a\r\r\n");
            t.feed(format!("{full} \x1b[K\r\r\n  b\x1b[K\r\r\n").as_bytes());
            let screen = t.extract_text(t.commands.input.unwrap(), t.cursor_position());
            assert_eq!(screen, format!("echo a        1 I\n{full} \n  b\n"));
            t.feed(format!("\x1b]133;C;cmdline_url={}\x07", encode(&command)).as_bytes());
            assert_eq!(typed(&t), Some(&*command));
        }
    }

    #[test]
    fn a_command_typed_over_the_right_prompt_is_told_from_a_cut_word() {
        for (line, reported, kept) in [
            ("echo hello", "echo hello", true),
            ("echo hello-12345", "echo hello-12345", true),
            ("echo hello", "echo hell", false),
        ] {
            let mut t = Terminal::new(20, 5, Default::default());
            // PowerShell のテーマは、右側のプロンプトを入力の前に書いてカーソルを戻す。
            t.feed(b"\x1b]133;A\x07\x1b7\x1b[16G12:34\x1b8> \x1b]133;B\x07");
            t.feed(format!("{line}\r\n").as_bytes());
            t.feed(format!("\x1b]133;C;cmdline_url={}\x07", encode(reported)).as_bytes());
            assert_eq!(typed(&t), kept.then_some(reported), "{line}");
        }
    }

    fn run(t: &mut Terminal, command: &str, output: &str) -> CommandBlock {
        let url = encode(command);
        t.feed(
            format!("\r\r\n\x1b]133;C;cmdline_url={url}\x07{output}\x1b]133;D;3\x07").as_bytes(),
        );
        t.commands().back().unwrap().clone()
    }

    /// プロンプト、コマンド、出力としてコピーする文字列。
    fn copied(t: &mut Terminal, b: &CommandBlock) -> [String; 3] {
        let screen = t.extract_text(b.input, b.output);
        let typed = b.command.as_deref().unwrap_or(&screen);
        [
            t.extract_text(b.prompt, b.input),
            typed.strip_suffix('\n').unwrap_or(typed).to_owned(),
            t.extract_text(b.output, b.end.unwrap()),
        ]
    }

    fn at(line: u64, cell: u32) -> TextPos {
        TextPos { line, cell }
    }

    #[test]
    fn copying_skips_only_the_wrap_space_before_a_wide_character() {
        for (cols, mode, shown, command) in [
            (5, "", "aa 日", "aa日"),
            (5, "", "本 日", "本日"),
            (5, "", "👨‍👩‍👧 日", "👨‍👩‍👧日"),
            (5, "", "👨‍👩‍👧 日", "👨‍👩‍👧 日"),
            (6, "", "👨‍👩‍👧  日", "👨‍👩‍👧 日"),
            (9, "\x1b[?2027l", "👨‍👩‍👧 日", "👨‍👩‍👧日"),
        ] {
            let mut t = Terminal::new(cols, 5, Default::default());
            t.feed(format!("{mode}\x1b]133;A\x07> \x1b]133;B\x07{shown}").as_bytes());
            let b = run(&mut t, command, "");
            assert_eq!(copied(&mut t, &b)[1], command, "{cols} cols, {shown}");
        }
    }

    #[test]
    fn a_command_after_a_shortened_prompt_is_only_what_was_typed() {
        for (shown, reported, command) in [
            ("❯ ls", "ls", "ls"),
            ("[12:34] $ ls   12:34", "ls", "ls"),
            ("→ a\r\nfor> b", "a\nb", "a\nb"),
            // zsh が展開したコマンドは、打った行の下にある。
            ("❯ sudo !!   12:34\r\nsudo ls", "sudo ls", "sudo ls"),
            ("~/x $ !!\r\nls\r\nhook: ls", "ls", "ls"),
            // 画面と違えば、プロンプトの末尾だと言い切れる記号の後ろから、画面のまま取り出す。
            (
                "❯ sudo !!\r\nhook: sudo ls",
                "sudo ls",
                "sudo !!\nhook: sudo ls",
            ),
            ("$ # rm x", "rm x", "# rm x"),
            ("❯ sudo rm x", "rm x", "sudo rm x"),
            ("❯ echo a", "rm x", "echo a"),
            ("❯ a\r\nfor> c", "a\nb", "a\nfor> c"),
            // 言い切れなければ、一部だけを残さずに、空にする。
            ("~/x $ !!\r\nhook: ls", "ls", ""),
            ("~/x $ # rm x", "rm x", ""),
            ("→ sudo rm x", "rm x", ""),
            ("→ a\r\nfor> c", "a\nb", ""),
            ("run rm x", "rm x", ""),
            ("→ rm x", "rm \u{200b}x", ""),
            ("", "rm x", ""),
        ] {
            // 1 行と 2 行のプロンプトから、続きを打っているうちに短くする。
            for prompt in ["~/project main $ ", "~/project main\r\n$ "] {
                let mut t = Terminal::new(40, 12, Default::default());
                t.feed(format!("\x1b]133;A\x07\r\x1b[J{prompt}\x1b]133;B\x07typed").as_bytes());
                t.feed(format!("\x1b[H\x1b[J{shown}").as_bytes());
                let b = run(&mut t, reported, "out\r\n");
                let context = format!("{prompt:?} {shown:?} {reported:?}");
                let [_, typed, output] = copied(&mut t, &b);
                assert_eq!((&*typed, &*output), (command, "out\n"), "{context}");
                assert_eq!((b.prompt, b.status), (at(0, 0), Some(3)), "{context}");
            }
        }
        // 描き直す前の入力の位置に、シェルのフックが同じコマンドを表示した。
        let mut t = Terminal::new(40, 12, Default::default());
        t.feed("\x1b]133;A\x07~\r\n$ \x1b]133;B\x07\x1b[H\x1b[J❯ ls\r\n+ ls".as_bytes());
        let b = run(&mut t, "ls", "");
        assert_eq!((b.prompt, b.input), (at(0, 0), at(0, 2)));
        assert_eq!(copied(&mut t, &b)[1], "ls");
        // 描き直していなければ、`133;B` の位置から取り出す。
        for (shown, command) in [
            ("sudo !!   12:34\r\nsudo ls", "sudo ls"),
            ("sudo !!\r\nhook: sudo ls", "sudo !!\nhook: sudo ls"),
        ] {
            let mut t = Terminal::new(40, 12, Default::default());
            t.feed(format!("\x1b]133;A\x07\r\x1b[J→ \x1b]133;B\x07\x1b[J{shown}").as_bytes());
            let b = run(&mut t, "sudo ls", "");
            assert_eq!(b.input, at(0, 2));
            assert_eq!(copied(&mut t, &b)[1], command);
        }
    }

    #[test]
    fn blanks_left_by_the_line_editor_are_not_part_of_the_output() {
        // PSReadLine は、3 行にわたって打った文字を、同じ数の空白を書いて消す。
        let (typed, blanks) = ("x".repeat(40), " ".repeat(40));
        let edited = format!("PS> \x1b]133;B\x07{typed}\x1b[1;5H{blanks}\x1b[1;5Hls");
        for (output, expected) in [
            ("a\r\n1\r\n2\r\n", "a\n1\n2\n"),
            ("a\r\n", "a\n"),
            ("", ""),
            // コマンドが書いた空白は残す。
            ("a  \r\n   \r\n", "a  \n   \n"),
        ] {
            let mut t = Terminal::new(20, 8, Default::default());
            t.feed(format!("\x1b]133;A\x07{edited}").as_bytes());
            let b = run(&mut t, "ls", output);
            assert_eq!(copied(&mut t, &b), ["PS> ", "ls", expected]);
            // 幅を広げても、コマンドの行と出力の行はつながらない。
            t.resize(80, 8);
            assert_eq!(t.row_text(0).trim_end(), "PS> ls");
        }
        // 色や下線の付いた空白は、画面に見えているので残す。
        for (sgr, shown) in [
            ("\x1b[44m", true),
            ("\x1b[4m", true),
            ("\x1b[7m", true),
            ("\x1b[9m", true),
            ("\x1b[53m", true),
            ("\x1b]8;;https://example.com\x07", true),
            ("\x1b[31;1m", false),
        ] {
            let mut t = Terminal::new(20, 8, Default::default());
            t.feed(b"\x1b]133;A\x07PS> \x1b]133;B\x07ls");
            t.feed(format!("\x1b[2;1H{sgr}     \x1b[m\x1b]8;;\x07\x1b[1;7H").as_bytes());
            let b = run(&mut t, "ls", "a\r\n");
            let expected = if shown { "a    \n" } else { "a\n" };
            assert_eq!(copied(&mut t, &b)[2], expected, "{sgr:?}");
        }
    }

    #[test]
    fn rows_joined_by_the_blanks_of_the_line_editor_are_separate_lines() {
        // PSReadLine の `InvokePrompt()` は、プロンプトの行を空白で埋めてから描き直す。
        let command = "if (1) {\n7\n}";
        for rows in [1, 2, 4] {
            let mut t = Terminal::new(20, 8, Default::default());
            let blanks = " ".repeat(20 * rows);
            t.feed(format!("\x1b]133;A\x07~\r\n> \x1b]133;B\x07\x1b[1;1H{blanks}").as_bytes());
            t.feed(b"\x1b[1;1H\x1b]133;A\x07> \x1b]133;B\x07if (1) {\r\n>> 7\r\n>> }");
            let b = run(&mut t, command, "7\r\n");
            assert_eq!(copied(&mut t, &b), ["> ", command, "7\n"], "{rows}");
        }
        // 画面と違うコマンドは、行を分けて比べても使わない。
        let mut t = Terminal::new(20, 8, Default::default());
        let blanks = " ".repeat(40);
        t.feed(format!("\x1b]133;A\x07> \x1b]133;B\x07{blanks}\x1b[1;3Ha\r\n>> b").as_bytes());
        let b = run(&mut t, "a\nc", "");
        assert_eq!(b.command, None);
    }

    #[test]
    fn a_shortened_prompt_is_measured_in_the_cells_it_was_drawn_in() {
        const COLS: usize = 21;
        // zsh は、右端に入り切らない全角文字の前に空白を書いて折り返す。
        fn wrapped(mut col: usize, text: &str) -> String {
            let mut shown = String::new();
            for c in text.chars() {
                let width = usize::from(crate::width::char_width(c));
                if width == 2 && col % COLS == COLS - 1 {
                    shown.push(' ');
                    col += 1;
                }
                shown.push(c);
                col += width;
            }
            shown
        }
        for mode in ["\x1b[?2027l", "\x1b[?2027h"] {
            for prompt in ["% ", "❤️ ❯ ", "👨‍👩‍👧 ❯ ", "🇯🇵 e\u{301}% "] {
                for command in ["echo 日本語日本語日本語", "echo a日本語日本語日本語"]
                {
                    for mark in ["\x1b]133;B\x07", ""] {
                        let mut t = Terminal::new(COLS, 6, Default::default());
                        // zsh で PROMPT_CR を無効にすると、改行で終わらない出力のすぐ後ろに
                        // プロンプトが続く。描き直すときは行頭へ戻るので、長い行の途中から始まる。
                        // 右端に入り切らない文字のぶん、セルの番号は画面の幅の倍数からずれる。
                        t.feed(format!("{mode}{}", "日".repeat(65)).as_bytes());
                        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07ls");
                        t.feed(format!("\r\x1b[J{prompt}{mark}").as_bytes());
                        let row = t.text_pos_of(t.cursor().0, 0);
                        let input = t.cursor_position();
                        assert_ne!(row.cell as usize % COLS, 0);
                        t.feed(wrapped(t.cursor().1, command).as_bytes());
                        let b = run(&mut t, command, "");
                        assert_eq!((b.prompt, b.input), (row, input), "{prompt:?} {mark:?}");
                        assert_eq!(copied(&mut t, &b)[..2], [prompt, command]);
                    }
                }
            }
        }
    }

    #[test]
    fn a_record_starts_where_its_prompt_was_last_drawn() {
        const A: &str = "\x1b]133;D;0\x07\x1b]133;A\x07";
        // テーマは、プロンプトの最後でも下を消すことがある。
        const P: &str = "~\r\n$ \x1b[J\x1b]133;B\x07";
        let blanks = " ".repeat(40);
        // 前の出力の後に届く文字と、プロンプト、入力、前の出力の終わりの位置。
        for (name, bytes, prompt, input, end) in [
            (
                "zsh without PROMPT_SP, after an unfinished line",
                format!("{A}\r\x1b[J{P}"),
                at(3, 0),
                at(4, 2),
                Some(at(3, 0)),
            ),
            (
                "zsh, with a theme that erases below each row",
                format!("\r\n{A}\r\x1b[J~\r\n\x1b[J$ \x1b]133;B\x07"),
                at(4, 0),
                at(5, 2),
                Some(at(4, 0)),
            ),
            (
                "zsh, below the notice of a finished job",
                format!("\r\n{A}\r\x1b[J{P}l\r\r\n[1]  + done\r\n\x1b[J{P}"),
                at(7, 0),
                at(8, 2),
                Some(at(4, 0)),
            ),
            (
                "zsh, on a cleared screen",
                format!("\r\n{A}\r\x1b[J{P}l\x1b[H\x1b[2J\x1b[J{P}"),
                at(6, 0),
                at(7, 2),
                Some(at(4, 0)),
            ),
            (
                "bash, on a cleared screen",
                format!("\r\n{A}{P}l\x1b[H\x1b[2J{P}"),
                at(6, 0),
                at(7, 2),
                Some(at(4, 0)),
            ),
            // OS 標準の ConPTY では、カーソルを動かす前の位置に `133;A` が届く。
            (
                "PowerShell, in the same place",
                format!("\r\n{A}{P}l\x1b[5;1H{blanks}\x1b[6;121H{A}\x1b[5;1H{P}"),
                at(4, 0),
                at(4, 22),
                Some(at(4, 0)),
            ),
            (
                "PowerShell, on a cleared screen",
                format!("\r\n{A}{P}l\x1b[2J\x1b[H\x1b[K\x1b[6;4H{A}\x1b[H{P}"),
                at(6, 0),
                at(7, 2),
                Some(at(4, 0)),
            ),
            (
                "PowerShell, on a screen cleared twice",
                format!("\r\n{A}{P}\x1b[2J{A}\x1b[H{P}\x1b[2J\x1b[H\x1b[2;3H{A}\x1b[H{P}"),
                at(8, 0),
                at(9, 2),
                Some(at(4, 0)),
            ),
        ] {
            let mut t = Terminal::new(20, 12, Default::default());
            t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07seq\r\n\x1b]133;C\x071\r\n2\r\nend");
            t.feed(bytes.as_bytes());
            // 画面から履歴に移った出力も、前のプロンプトの手前までを記録する。
            let ends: Vec<_> = t.commands().iter().filter_map(|b| b.end).collect();
            assert_eq!(ends, Vec::from_iter(end), "{name}");
            t.feed(b"ls");
            let b = run(&mut t, "ls", "out\r\n");
            assert_eq!((b.prompt, b.input), (prompt, input), "{name}");
            assert_eq!(copied(&mut t, &b)[1..], ["ls", "out\n"], "{name}");
        }
    }

    #[test]
    fn a_prompt_redrawn_without_marks_copies_only_the_new_input() {
        let mut t = Terminal::new(20, 6, Default::default());
        t.feed(b"before\r\n\x1b]133;A\x07$ \x1b]133;B\x07l\x1b[H\x1b[2J$ ls");
        let b = run(&mut t, "ls", "out\r\n");
        assert_eq!(copied(&mut t, &b)[1..], ["ls", "out\n"]);
        assert_eq!(b.prompt, at(2, 0));
    }

    #[test]
    fn a_continuation_line_on_a_cleared_screen_is_not_a_whole_command() {
        // 続きの行で Ctrl+L を押すと、zsh はその行だけを描き直す。1 行目は、もう見えない。
        for mark in ["for> ", "> "] {
            let mut t = Terminal::new(40, 12, Default::default());
            type_in_zsh(&mut t, &["for i in 1 2; do", "echo $i"]);
            t.feed(format!("\r\x1b[J{mark}d\x1b[H\x1b[2J\x1b[J{mark}d\x1b[Kone").as_bytes());
            let b = run(&mut t, "for i in 1 2; do\necho $i\ndone", "1\r\n2\r\n");
            assert_eq!(copied(&mut t, &b)[1..], ["", "1\n2\n"], "{mark:?}");
            assert_eq!((b.prompt, b.status), (at(0, 0), Some(3)), "{mark:?}");
        }
    }

    #[test]
    fn a_shell_that_sends_only_marks_is_recorded_from_them() {
        let mut t = Terminal::new(40, 12, Default::default());
        let mut record = |bytes: &str| {
            let count = t.commands().len();
            t.feed(bytes.as_bytes());
            let b = t.commands().back()?;
            (t.commands().len() > count).then_some([b.prompt, b.input, b.output])
        };
        let run = "\x1b]133;C\x07out\r\n\x1b]133;D;0\x07";
        // プロンプトの行に、打った文字のほかの文字があっても、`133;B` の位置から始まる。
        let bytes = format!("\x1b]133;A\x07\x1b[J~\r\n$ \x1b]133;B\x07> ls\r\n{run}");
        assert_eq!(record(&bytes), Some([at(0, 0), at(1, 2), at(2, 0)]));
        // 入力の始まりが届かないか、何も打っていなければ、記録しない。
        assert_eq!(record(&format!("\x1b]133;A\x07$ ls\r\n{run}")), None);
        assert_eq!(record(&format!("\x1b]133;B\x07ls\r\n{run}")), None);
        assert_eq!(record("\x1b]133;A\x07$ \x1b]133;B\x07\x1b]133;C\x07"), None);
        // 入力の始まりより上で実行したら、出力だけを記録する。
        let bytes = format!("\r\n\x1b]133;A\x07~\r\n$ \x1b]133;B\x07ls\r\x1b[A\x1b[J% ls\r\n{run}");
        let [prompt, input, output] = record(&bytes).unwrap();
        assert_eq!((prompt.cell, input), (0, output));
        assert_eq!(output.line, prompt.line + 1);
    }

    #[test]
    fn a_typed_command_survives_scrolling_and_resizing() {
        let lines = ["for i in a b; do", "", "  echo 日本語の長い行 $i", "done"];
        let command = lines.join("\n");
        // 3 行の画面では、実行するまでに先頭が履歴へ移る。
        let mut t = Terminal::new(24, 3, Default::default());
        type_in_zsh(&mut t, &lines);
        assert!(t.history().next_id() > 0);
        t.feed(format!("\x1b]133;C;cmdline_url={}\x07", encode(&command)).as_bytes());
        assert_eq!(typed(&t), Some(&*command));
        for cols in [11, 60, 24] {
            t.feed(&b"output\r\n".repeat(20));
            t.resize(cols, 4);
            assert_eq!(typed(&t), Some(&*command));
        }
        // 行が履歴から消えたら、記録と一緒に手放す。
        let kept = Arc::downgrade(t.commands()[0].command.as_ref().unwrap());
        t.feed(b"\x1b]133;D;0\x07\r\n\r\n\r\n\r\n\x1b[3J\x1b]133;A\x07");
        assert!(t.commands().is_empty());
        assert_eq!(kept.strong_count(), 0);
    }

    #[test]
    fn typed_commands_share_a_limit_and_the_oldest_lose_their_text() {
        let long = "x".repeat(4000);
        let mut t = Terminal::new(80, 5, Default::default());
        let mut run = |lines: &[&str]| {
            type_in_zsh(&mut t, lines);
            let url = encode(&lines.join("\n"));
            t.feed(format!("\x1b]133;C;cmdline_url={url}\x07\x1b]133;D;0\x07").as_bytes());
            t.commands()
                .iter()
                .map(|b| b.command.as_ref().map_or(0, |s| s.len()))
                .collect::<Vec<_>>()
        };
        for _ in 0..20 {
            run(&["a", &long]);
        }
        let sizes = run(&["ls"]);
        let kept = TYPED_MAX_BYTES / 4002;
        assert_eq!(sizes.len(), 21);
        assert_eq!(sizes[..20 - kept], vec![0; 20 - kept]);
        assert_eq!(sizes[20 - kept..20], vec![4002; kept]);
        assert_eq!(sizes[20], 2);

        // 画面の空白をそのまま取り出すと長くなり過ぎるものは持たない。
        let gap = " ".repeat(OSC_MAX_BYTES);
        t.feed(format!("\x1b]133;A\x07$ \x1b]133;B\x07a{gap}b  1 I\r\n").as_bytes());
        t.feed(b"\x1b]133;C;cmdline_url=a%20b\x07");
        assert_eq!(typed(&t), None);
    }
}
