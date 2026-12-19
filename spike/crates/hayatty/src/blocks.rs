use hayatty_vt::{CommandBlock, Terminal, TextPos, width::char_width};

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

pub struct Filter {
    pub block: TextPos,
    pub command: String,
    pub query: String,
    pub case: bool,
    pub exclude: bool,
    pub offset: usize,
    pub total: usize,
    pub matched: usize,
    pub rows: Vec<String>,
    pub result: String,
    output: String,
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
            result: String::new(),
            output: extract(term, b, Part::Output),
        };
        f.apply(cols);
        f
    }
    pub fn refresh(&mut self, term: &mut Terminal, b: &CommandBlock, cols: usize) {
        let offset = self.offset;
        self.output = extract(term, b, Part::Output);
        self.apply(cols);
        self.offset = offset.min(self.rows.len().saturating_sub(1));
    }
    pub fn apply(&mut self, cols: usize) {
        self.offset = 0;
        self.total = 0;
        self.matched = 0;
        self.result.clear();
        self.rows.clear();
        let query = if self.case {
            self.query.clone()
        } else {
            self.query.to_lowercase()
        };
        for line in self.output.lines() {
            self.total += 1;
            let found = if self.case {
                line.contains(&query)
            } else {
                line.to_lowercase().contains(&query)
            };
            if !query.is_empty() && found == self.exclude {
                continue;
            }
            if self.matched > 0 {
                self.result.push('\n');
            }
            self.matched += 1;
            self.result.push_str(line);
            let (mut start, mut used) = (0, 0);
            for (i, c) in line.char_indices() {
                let w = char_width(c) as usize;
                if used + w > cols {
                    self.rows.push(line[start..i].to_owned());
                    start = i;
                    used = 0;
                }
                used += w;
            }
            self.rows.push(line[start..].to_owned());
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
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
    fn filter_preserves_logical_lines_and_original_output() {
        let mut t = Terminal::new(32, 5, Default::default());
        t.feed("\x1b]133;A\x07$ \x1b]133;B\x07test\r\n\x1b]133;C\x07OK\r\nError 日本語\r\nerror two\r\n\x1b]133;D;1\x07".as_bytes());
        let b = t.commands()[0].clone();
        let mut f = Filter::new(&mut t, &b, false, 6);
        f.query = "error".into();
        f.apply(6);
        assert_eq!(f.result, "Error 日本語\nerror two");
        assert_eq!(f.matched, 2);
        f.case = true;
        f.apply(6);
        assert_eq!(f.result, "error two");
        f.exclude = true;
        f.apply(6);
        assert_eq!(f.result, "OK\nError 日本語");
        assert_eq!(
            extract(&mut t, &b, Part::Output),
            "OK\nError 日本語\nerror two"
        );
    }
}
