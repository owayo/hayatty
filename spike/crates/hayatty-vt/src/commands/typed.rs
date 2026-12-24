//! シェルが伝えたコマンドを画面と照らし合わせて、打った部分だけを読み取る。
//!
//! 画面のコマンドの行には、右側のプロンプトと続きの印（`for> ` など）も混ざっていて、画面だけでは
//! 見分けられない。一方、伝えられた文字列は、端末の中のどのプログラムでも送れる。そこで、伝えられた
//! 文字列に沿って、画面に見えている文字を読み取る。1 か所でも食い違えば使わない。

use crate::width::{char_width, str_width};
use std::{iter, ops::Range};

/// 続きの印とみなす長さの上限（文字数）。長くすると、照らし合わせる回数も増える。
const PROMPT_MAX_CHARS: usize = 64;

/// `screen` から `command` を読み取る。
///
/// `screen` は、幅 `cols` の画面の `col` 列目から始まる文字列で、論理行を改行でつないである。
/// 後ろに余った行は読まない。シェルのフックが、実行の前に何かを表示することがある。
///
/// `right` は、打つ前から 1 行目の右側にあった文字の範囲（列）。
pub(super) fn read(
    command: &str,
    screen: &str,
    col: usize,
    cols: usize,
    right: Range<usize>,
) -> Option<String> {
    let hidden = |c: char| c.is_control() && !matches!(c, '\n' | '\t');
    if command.trim().is_empty() || command.contains(hidden) {
        return None;
    }
    let (mut lines, mut rows) = (command.split('\n'), screen.split('\n'));
    let row = rows.next()?;
    let (mut typed, rest) = read_line(lines.next()?, row, col, cols, false)?;
    // PowerShell では、テーマが右側に出したプロンプトの上に、打った文字が重なることがある。
    let end = col + str_width(&row[..row.len() - rest.len()]);
    if !is_apart(rest) && !right.contains(&end) {
        return None;
    }
    for line in lines {
        typed.push('\n');
        typed += &read_continuation(line, rows.next()?, cols)?;
    }
    Some(typed)
}

/// 行の残りが、打った文字の続きではないか。右側のプロンプトは、空白を空けて書かれる。
fn is_apart(rest: &str) -> bool {
    rest.is_empty() || rest.starts_with(' ')
}

/// 続きの印の後ろにある `line` を読み取る。印はシェルの設定で変わるので、長さだけを制限する。
fn read_continuation(line: &str, row: &str, cols: usize) -> Option<String> {
    let mut col = 0;
    row.char_indices()
        .chain([(row.len(), ' ')])
        .take(PROMPT_MAX_CHARS)
        .find_map(|(i, c)| {
            let read = read_line(line, &row[i..], col, cols, i > 0);
            col += usize::from(char_width(c));
            read.filter(|(_, rest)| is_apart(rest))
        })
        .map(|(typed, _)| typed)
}

/// `row` の先頭から `line` を読み取り、行の残りと一緒に返す。`after_prompt` は、`row` の前に
/// 続きの印があるか。
///
/// 空白は画面にあるだけ取り出す。zsh の HIST_REDUCE_BLANKS は、続く空白を詰めて伝える。タブは
/// 画面では空白に広がるので、伝えられたとおりに戻す。
fn read_line<'a>(
    mut line: &str,
    mut row: &'a str,
    mut col: usize,
    cols: usize,
    after_prompt: bool,
) -> Option<(String, &'a str)> {
    let mut typed = String::new();
    loop {
        let text = line.trim_start_matches([' ', '\t']);
        let blanks = &line[..line.len() - text.len()];
        let rest = row.trim_start_matches(' ');
        let mut shown = row.len() - rest.len();
        col += shown;
        let Some(c) = text.chars().next() else {
            typed += &blanks[..blanks.len().min(shown)];
            return Some((typed, row));
        };
        let width = usize::from(char_width(c));
        if shown > 0 || !blanks.is_empty() {
            // 全角文字が右端に入り切らないとき、zsh は空白を 1 つ書いてから折り返す。
            if width == 2 && col.is_multiple_of(cols) && shown > blanks.len() {
                shown -= 1;
            }
            let tab = blanks.contains('\t');
            let agrees = if !typed.is_empty() {
                blanks.is_empty() == (shown == 0)
            } else {
                // 印の後ろの空白のうち、どこからが打ったものかは分からない。数が合う所から読む。
                tab || !after_prompt || blanks.len() == shown
            };
            if !agrees || blanks.len() > shown {
                return None;
            }
            if tab {
                typed += blanks;
            } else {
                typed.extend(iter::repeat_n(' ', shown));
            }
        }
        typed.push(c);
        row = rest.strip_prefix(c)?;
        line = &text[c.len_utf8()..];
        col += width;
    }
}

#[cfg(test)]
mod tests {
    // 幅 20 の画面で、2 セルのプロンプトの後ろから読む。右端の 5 セルには、先に文字があった。
    fn read(command: &str, screen: &str) -> Option<String> {
        super::read(command, screen, 2, 20, 15..20)
    }

    #[test]
    fn text_around_the_command_is_left_out() {
        for (command, screen) in [
            ("echo hello", "echo hello     1 I"),
            ("echo 日本語", "echo 日本語 1 I"),
            (
                "for i in 1; do\necho $i\ndone",
                "for i in 1; do 1 I\nfor> echo $i    <for\nfor> done       <for",
            ),
            ("if (1) {\n\n  2\n}", "if (1) {      1 I\n>> \n>>   2\n>> }"),
            // 印は無いこともある。
            ("echo a\n  b", "echo a         1 I\n  b"),
            // 空の行で始まる、または終わる。
            ("\nls\n", "               1 I\nls\n>> "),
            ("gst", "gst            1 I\nFound existing alias"),
            // 右側の `12:34` に重なるまで打った。
            ("echo hello-12345", "echo hello-1234534"),
        ] {
            assert_eq!(read(command, screen).as_deref(), Some(command), "{screen}");
        }
    }

    #[test]
    fn blanks_come_from_the_screen_and_tabs_from_the_shell() {
        for (command, screen, typed) in [
            ("echo a b", " echo  a   b   1 I", " echo  a   b"),
            ("do\n echo $i", "do   1 I\n  echo   $i", "do\n  echo   $i"),
            ("a\tb", "a     b        1 I", "a\tb"),
            ("cat\n\ta\t b", "cat\n>       a        b", "cat\n\ta\t b"),
            ("echo  ", "echo           1 I", "echo  "),
            // シェルが履歴の候補を消した跡。
            ("echo a", "echo a         ", "echo a"),
        ] {
            assert_eq!(read(command, screen).as_deref(), Some(typed), "{screen}");
        }
    }

    #[test]
    fn a_blank_that_fills_the_edge_before_a_wide_character_was_not_typed() {
        let row = |blanks: &str, cells: usize| format!("{}{blanks}日本", "a".repeat(cells));
        // 右端に 1 セル残るときだけ、余分な空白がある。
        assert_eq!(read(&row("", 17), &row(" ", 17)), Some(row("", 17)));
        assert_eq!(read(&row(" ", 16), &row("  ", 16)), Some(row(" ", 16)));
        assert_eq!(read(&row("", 16), &row(" ", 16)), None);
        // 続きの行の幅は、印も含めて数える。
        let (line, shown) = (row("", 14), row(" ", 14));
        assert_eq!(
            read(&format!("x\n{line}"), &format!("x    1 I\nfor> {shown}")),
            Some(format!("x\n{line}"))
        );
        // 折り返しが無ければ、打った空白である。
        assert_eq!(read(&row(" ", 17), &row(" ", 17)), Some(row(" ", 17)));
    }

    #[test]
    fn a_command_that_disagrees_with_the_screen_is_rejected() {
        let far = format!("x\n{}y", "-".repeat(super::PROMPT_MAX_CHARS));
        for (command, screen) in [
            ("rm x", "echo hello     1 I"),
            ("rm x", "echo rm x      1 I"),
            ("echo hell", "echo hello     1 I"),
            ("echo hell", "echo hello"),
            ("echo hello 1", "echo hello     I"),
            ("echohello", "echo hello     1 I"),
            ("echo  hello", "echo hello     1 I"),
            ("e\tcho", "echo           1 I"),
            // 2 行目以降も、1 行ずつ順に確かめる。
            ("echo hello\nrm x", "echo hello     1 I"),
            ("echo hello\nrm x", "echo hello     1 I\n> ls"),
            ("a\nb\nc", "a    1 I\n> c\n> b"),
            ("a\nb", "a    1 I\n> \n> b"),
            ("x\ny", &far),
            ("", " echo a        1 I"),
            // 見えない文字と制御文字。
            ("echo \u{202e}a", "echo a         1 I"),
            ("echo \u{200b}a", "echo a         1 I"),
            ("echo a\r", "echo a         1 I"),
            ("echo \x1b[ma", "echo a         1 I"),
            ("echo \u{9b}a", "echo \u{9b}a         1 I"),
        ] {
            assert_eq!(read(command, screen), None, "{command:?}");
        }
    }
}
