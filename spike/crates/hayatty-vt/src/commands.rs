//! OSC 133 の印を画面の座標から論理行に変換する。本文は端末の既存の履歴だけに残す。打ったコマンドは、
//! そこからそのまま取り出せないときだけ別に持つ。
use crate::{OSC_MAX_BYTES, Terminal, TextPos};
use std::{collections::VecDeque, ops::Range, sync::Arc};

mod typed;

/// 端末ごとに持つ、打ったコマンドの合計の上限。1 件の長さは OSC の上限（4 KiB）に合わせる。
const TYPED_MAX_BYTES: usize = 64 * 1024;
/// 打ったコマンドを読み取るために、画面から取り出す長さの上限。
const SCREEN_MAX_BYTES: usize = 64 * 1024;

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
    /// 入力の始まりの行で、打つ前から右側にあった文字の範囲（論理行のセル）。
    right: Range<usize>,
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
    /// 次の文字が入る位置。右端まで書いて折り返しを保留している間は、最後の文字の次を返す。
    pub fn cursor_position(&self) -> TextPos {
        self.text_pos_of(self.row, self.next_col())
    }

    fn next_col(&self) -> usize {
        self.col + usize::from(self.pending_wrap)
    }

    /// `OSC 133;C` に付いたコマンドを画面と照らし合わせて返す。画面から取り出せば済むときは返さない。
    fn typed_command(&mut self, info: &str, input: TextPos, at: TextPos) -> Option<Arc<str>> {
        let encoded = info
            .split(';')
            .find_map(|field| field.strip_prefix("cmdline_url="))?;
        let command = percent_decode(encoded)?;
        let screen = self.extract_text_bounded(input, at, SCREEN_MAX_BYTES, usize::MAX)?;
        let screen = screen.strip_suffix('\n').unwrap_or(&screen);
        let (col, right) = (input.cell as usize, self.commands.right.clone());
        let typed = typed::read(&command, screen, col, self.cols, right)?;
        (typed != screen && typed.len() <= OSC_MAX_BYTES).then(|| typed.into())
    }

    /// カーソルの右側に書いてある文字の範囲。間の空白は含めない。
    fn text_right_of_cursor(&self, at: TextPos) -> Range<usize> {
        let row = self.cur_phys * self.cols;
        let cells = &self.cells[row + self.next_col()..row + self.cols];
        let gap = cells
            .iter()
            .take_while(|c| c.is_unwritten() || (c.codepoint() == 0x20 && !c.is_cluster()))
            .count();
        let col = at.cell as usize;
        col + gap..col + cells.len()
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
            "B" => {
                c.input = Some(at);
                self.commands.right = self.text_right_of_cursor(at);
            }
            "C" => {
                if let (Some(prompt), Some(input)) = (c.prompt.take(), c.input.take())
                    && prompt <= input
                    && input < at
                {
                    let command = self.typed_command(info, input, at);
                    let c = &mut self.commands;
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
                        command,
                    });
                    // 上限を超えたら、古いものから捨てる。捨てたものは画面から取り出す。
                    let mut bytes = 0;
                    for b in c.blocks.iter_mut().rev() {
                        bytes += b.command.as_ref().map_or(0, |s| s.len());
                        if bytes > TYPED_MAX_BYTES {
                            b.command = None;
                        }
                    }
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
