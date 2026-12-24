//! OSC 133 の印を画面の座標から論理行に変換する。本文は端末の既存の履歴だけに残す。
use crate::{Terminal, TextPos};
use std::collections::VecDeque;

#[derive(Clone, Debug)]
pub struct CommandBlock {
    pub prompt: TextPos,
    pub input: TextPos,
    pub output: TextPos,
    pub end: Option<TextPos>,
    pub status: Option<i32>,
    pub cwd: String,
}
#[derive(Default)]
pub(crate) struct Commands {
    prompt: Option<TextPos>,
    input: Option<TextPos>,
    cwd: String,
    blocks: VecDeque<CommandBlock>,
    generation: u64,
}

impl Commands {
    /// `at` から先に、コマンドの出力ではない文字を書く前に呼ぶ。画面を消しても記録は元の行を指すので、
    /// `at` より先の範囲を切り詰め、出力が `at` より先で始まる記録は捨てる。
    pub(crate) fn end_before(&mut self, at: TextPos) {
        self.blocks.retain(|b| b.output <= at);
        for b in &mut self.blocks {
            b.end = b.end.map(|end| end.min(at));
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
    pub fn cursor_position(&self) -> TextPos {
        let (row, col) = self.cursor();
        self.text_pos_of(row, col)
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
        if matches!(mark, "A" | "D") {
            self.pext.progress = None;
        }
        let at = self.cursor_position();
        let first = self.history().first_id();
        let c = &mut self.commands;
        while c
            .blocks
            .front()
            .is_some_and(|b| b.end.is_some_and(|end| end.line < first))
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
                c.prompt = Some(at);
                c.input = None;
            }
            "B" => c.input = Some(at),
            "C" => {
                if let (Some(prompt), Some(input)) = (c.prompt.take(), c.input.take())
                    && prompt <= input
                    && input < at
                {
                    while c.blocks.back().is_some_and(|b| b.prompt >= prompt) {
                        c.blocks.pop_back();
                    }
                    if c.blocks.len() >= 1024 {
                        c.blocks.pop_front();
                    }
                    c.blocks.push_back(CommandBlock {
                        prompt,
                        input,
                        output: at,
                        end: None,
                        status: None,
                        cwd: c.cwd.clone(),
                    });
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
}
