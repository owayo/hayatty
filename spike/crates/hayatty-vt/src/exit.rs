//! シェルが終わった端末の後始末と、終わったことを知らせる 1 行。
use crate::parser::Parser;
use crate::row::row_take_len;
use crate::{Color, Style, Terminal};

impl Terminal {
    /// シェルが終わったときに呼ぶ。実行中のコマンドを `status` で閉じ、出力のすぐ下に `notice` を書く。
    ///
    /// 全画面のアプリがシェルごと終わると、後始末のシーケンスは届かない。代替画面なら主画面へ戻り、
    /// 次の 1 行の書き方に影響する状態を戻す。画面の文字、履歴、配色は変えない。
    pub fn finish_shell(&mut self, status: Option<i32>, notice: &str, color: Color) {
        // 途中まで届いたシーケンスと文字には、続きが来ない。
        self.parser = Parser::new();
        self.cancel_clipboard_transfer();
        self.cancel_image_transfer();
        self.cancel_sync_output();
        if self.alternate_screen() {
            self.discard_alternate_images();
            self.leave_alt_screen();
            self.restore_cursor();
        }
        let mark = status.map_or_else(|| "D".to_owned(), |code| format!("D;{code}"));
        self.shell_mark(mark.as_bytes());
        self.soft_reset();
        self.autowrap = true;
        self.move_below_output();
        // どのコマンドの記録にも `notice` を含めない。
        let at = self.cursor_position();
        self.commands.end_before(at);
        self.cur_style = Style {
            fg: color,
            ..Style::default()
        };
        self.style_dirty = true;
        // 解析を通らずに書くので、消す文字の数をここで足す。数え方は `Parser` の経路と同じ。
        self.styles_seen.lost += notice.len();
        for c in notice.chars() {
            self.print_char(if c.is_control() { ' ' } else { c });
        }
        self.cur_style = Style::default();
        self.style_dirty = true;
    }

    /// 書かれている最後の行の下で、論理行の先頭になる所へ移る。
    fn move_below_output(&mut self) {
        // カーソルを上へ戻したまま終わったアプリの文字には重ねない。
        let used = |&row: &usize| {
            let meta = self.row_meta(row);
            meta.continues() || row_take_len(self.row_cells(row), &meta) > 0
        };
        if let Some(last) = (self.row..self.rows).rfind(used) {
            self.cursor_to(last, 0);
            self.linefeed();
        }
        // 空の行でも、途中の桁や、上の行から折り返した続きのことがある。
        let at = self.cursor_position();
        if at.cell != 0 || self.line_continues_previous(at.line) {
            self.carriage_return();
            self.linefeed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN: &str = "\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07";
    const INK: Color = Color::rgb(1, 2, 3);

    fn finished(cols: usize, rows: usize, output: &[u8], notice: &str) -> Terminal {
        let mut t = Terminal::new(cols, rows, Default::default());
        t.set_clipboard_writes(true);
        t.feed(RUN.as_bytes());
        t.feed(output);
        t.finish_shell(Some(1), notice, INK);
        t
    }

    /// 何か書かれている最後の行まで。
    fn rows_of(t: &Terminal) -> Vec<String> {
        let mut rows: Vec<_> = (0..t.rows()).map(|r| t.row_text(r)).collect();
        while rows.last().is_some_and(String::is_empty) {
            rows.pop();
        }
        rows
    }

    /// 知らせだけが 1 つの論理行になり、ほかの出力の書式を引き継いでいない。
    fn assert_notice(t: &mut Terminal, notice: &str, context: &str) {
        let (row, _) = t.cursor();
        let line = t.line_id_of_row(row);
        assert_eq!(
            t.logical_line_text(line).as_deref(),
            Some(notice),
            "{context}"
        );
        let plain = Style {
            fg: INK,
            ..Style::default()
        };
        for row in (0..=row).filter(|&r| t.line_id_of_row(r) == line) {
            for cell in t.row_cells(row).iter().filter(|c| c.codepoint() != 0) {
                assert_eq!(t.style_of(*cell), plain, "{context}");
            }
        }
        assert!(!t.has_replies(), "{context}");
    }

    #[test]
    fn the_notice_starts_on_a_line_of_its_own() {
        for (output, rows) in [
            ("", &["$ run", "bye"][..]),
            ("out\r\n", &["$ run", "out", "bye"]),
            ("out", &["$ run", "out", "bye"]),
            ("out\r\n\r\n", &["$ run", "out", "", "bye"]),
            ("out\r\n   ", &["$ run", "out", "   ", "bye"]),
            // 右端まで書いて、折り返しを保留している。
            ("12345678", &["$ run", "12345678", "bye"]),
            // 折り返した続きの行を消した。前の行とは別の行に書く。
            ("12345678abc\r\x1b[2K", &["$ run", "12345678", "", "bye"]),
            (
                "12345678abc\r\x1b[2K\x1b[A",
                &["$ run", "12345678", "", "bye"],
            ),
        ] {
            let mut t = finished(8, 6, output.as_bytes(), "bye");
            assert_eq!(rows_of(&t), rows, "{output:?}");
            assert_notice(&mut t, "bye", output);
        }
    }

    #[test]
    fn text_left_below_the_cursor_is_not_overwritten() {
        for output in [
            "one\r\ntwo\r\nthree\x1b[2A",
            "one\r\ntwo\r\nthree\x1b[1;1H",
            "one\r\ntwo\r\nthree\x1b[2A\r",
        ] {
            let mut t = finished(8, 6, output.as_bytes(), "bye");
            assert_eq!(rows_of(&t), ["$ run", "one", "two", "three", "bye"]);
            assert_notice(&mut t, "bye", output);
        }
        // 画面の一番下まで使っていれば、1 行送る。
        let mut t = finished(8, 4, b"one\r\ntwo\r\nthree\x1b[H", "bye");
        assert_eq!(rows_of(&t), ["one", "two", "three", "bye"]);
        assert_eq!(t.history_mut().line_text(0).as_deref(), Some("$ run"));
    }

    #[test]
    fn a_full_screen_app_gives_way_to_the_output_before_it() {
        for enter in [
            "\x1b[?1049h",
            "\x1b7\x1b[?47h",
            "\x1b[?1048;1047h",
            // カーソルを保存しないアプリ。
            "\x1b[?47h",
        ] {
            for back in ["", "\x1b[H", "\x1b[6;1H", "\x1b[2;3r\x1b[?6h\x1b[2;1H"] {
                let output = format!("out\r\n{enter}\x1b[2J\x1b[Hfull\r\nscreen{back}");
                let mut t = finished(8, 6, output.as_bytes(), "bye");
                assert!(!t.alternate_screen());
                assert_eq!(rows_of(&t), ["$ run", "out", "bye"], "{output:?}");
                assert_notice(&mut t, "bye", &output);
            }
        }
    }

    #[test]
    fn modes_and_styles_of_the_output_end_with_the_shell() {
        for state in [
            "\x1b[1;2r\x1b[3;1H",
            "\x1b[2;5r\x1b[?6h\x1b[2;1H",
            "\x1b[4h",
            "\x1b[?7l",
            "\x1b[20h",
            "\x1b(0",
            "\x1b)0\x0e",
            "\x1b[1;3;4;7;8;9;53;31;44;58;5;1m",
            "\x1b[1\"q",
            "\x1b]8;;https://example.com\x07",
            "\x1b[?2026h",
            // 代替画面に入る前の書式と文字集合も戻す。
            "\x1b[7m\x1b(0\x1b[?1049h\x1b[m\x1b(B",
        ] {
            let notice = "bye, 折り返す aqx";
            let mut t = finished(8, 6, format!("out\r\n{state}").as_bytes(), notice);
            assert_eq!(rows_of(&t)[..2], ["$ run", "out"], "{state:?}");
            assert_eq!(t.cursor().0, 4, "{state:?}");
            assert_notice(&mut t, notice, state);
            assert!(!t.modes().sync_output);
        }
    }

    #[test]
    fn a_sequence_cut_short_does_not_swallow_the_notice() {
        for part in [
            b"\x1b".as_slice(),
            b"\x1b(",
            b"\x1b[",
            b"\x1b[3",
            b"\x1b[?1049",
            b"\x1b]0;title",
            b"\x1b]0;title\x1b",
            b"\x1b]52;c;QUJD",
            b"\x1bP$q",
            b"\x1b_Ga=T,U=1,i=1,c=2,r=1,f=24,s=1,v=1;AAAA",
            b"\x1b_Ga=T,U=1,i=1,c=2,r=1,f=24,s=1,v=1;AAAA\x1b",
            &"あ".as_bytes()[..1],
            &"あ".as_bytes()[..2],
        ] {
            let context = String::from_utf8_lossy(part).into_owned();
            let mut t = finished(8, 6, &[b"out\r\n", part].concat(), "bye");
            assert_eq!(rows_of(&t), ["$ run", "out", "bye"], "{context:?}");
            assert_notice(&mut t, "bye", &context);
            assert!(t.take_clipboard_write().is_none());
            assert!(t.title().is_none());
            assert_eq!(t.image_bytes(), 0);
        }
    }

    #[test]
    fn a_long_notice_wraps_and_scrolls_as_one_line() {
        let notice = "シェルは終了しました (1)。";
        for region in ["", "\x1b[1;2r\x1b[3;1H"] {
            let output = format!("one\r\ntwo\r\n{region}three");
            let mut t = finished(10, 3, output.as_bytes(), notice);
            assert_eq!(rows_of(&t), ["シェルは終", "了しました", " (1)。"]);
            assert_notice(&mut t, notice, region);
            t.resize(40, 3);
            assert_eq!(t.row_text(t.cursor().0), notice);
        }
    }

    #[test]
    fn control_characters_in_the_notice_become_spaces() {
        let mut t = finished(20, 4, b"", "a\r\nb\x1b[31mc\u{9b}d");
        assert_eq!(rows_of(&t), ["$ run", "a  b [31mc d"]);
        assert_notice(&mut t, "a  b [31mc d", "");
    }

    #[test]
    fn the_running_command_ends_before_the_notice() {
        for status in [Some(1), Some(0), Some(-1), None] {
            for output in ["one\r\ntwo\r\n", "one\r\ntwo", "one\r\ntwo\x1b[?1049hfull"] {
                let mut t = Terminal::new(20, 4, Default::default());
                t.feed(RUN.as_bytes());
                t.feed(output.as_bytes());
                t.finish_shell(status, "bye", INK);
                let b = t.commands()[0].clone();
                assert_eq!(b.status, status);
                let text = t.extract_text(b.output, b.end.unwrap());
                assert_eq!(text.trim_end(), "one\ntwo", "{output:?}");
            }
        }
    }

    #[test]
    fn records_of_cleared_text_do_not_reach_the_notice() {
        let done = "\x1b]133;D;0\x07";
        let prompt = "\x1b]133;A\x07$ \x1b]133;B\x07";
        for (output, rows, copies) in [
            // プロンプトで画面を消した。前の出力は履歴に残り、終了の知らせは含まない。
            (
                format!("1\r\n2\r\n{done}{prompt}\x1b[H\x1b[2J$ "),
                &["$ ", "bye"][..],
                &[("run", "1\n2")][..],
            ),
            // 1 つ目の出力の途中から消して、次のプロンプトを出した。
            (
                format!("1\r\n2\r\n3\r\n{done}\x1b[3H\x1b[J{prompt}"),
                &["$ run", "1", "$ ", "bye"],
                &[("run", "1")],
            ),
            // 知らせを、コマンドの文字があった行に書く。
            ("1\r\n\x1b[H\x1b[2J".into(), &["bye"], &[]),
        ] {
            let mut t = finished(20, 8, output.as_bytes(), "bye");
            assert_eq!(rows_of(&t), rows, "{output:?}");
            let blocks = t.commands().clone();
            let mut read = |from, to| t.extract_text(from, to).trim_end().to_owned();
            let actual: Vec<_> = blocks
                .iter()
                .map(|b| (read(b.input, b.output), read(b.output, b.end.unwrap())))
                .collect();
            let expected = copies.iter().map(|&(a, b)| (a.to_owned(), b.to_owned()));
            assert_eq!(actual, expected.collect::<Vec<_>>(), "{output:?}");
        }
    }

    #[test]
    fn a_finished_command_keeps_its_result() {
        let mut t = Terminal::new(20, 6, Default::default());
        t.feed(RUN.as_bytes());
        t.feed(b"out\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07ex");
        let end = t.commands()[0].end;
        t.finish_shell(Some(1), "bye", INK);
        assert_eq!(rows_of(&t), ["$ run", "out", "$ ex", "bye"]);
        assert_eq!(t.commands().len(), 1);
        assert_eq!(t.commands()[0].end, end);
        assert_eq!(t.commands()[0].status, Some(0));
    }
}
