//! シェルが伝えたコマンドを画面と照らし合わせて、打った部分だけを読み取る。
//!
//! 画面のコマンドの行には、右側のプロンプトと続きの印（`for> ` など）も混ざっていて、画面だけでは
//! 見分けられない。一方、伝えられた文字列は、端末の中のどのプログラムでも送れる。そこで、伝えられた
//! 文字列に沿って、画面に見えている文字を読み取る。1 か所でも食い違えば使わない。

use crate::width::char_width;
use std::{iter, ops::Range};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// プロンプトや続きの印とみなす長さの上限（1 行の文字数）。長くすると、照らし合わせる回数も増える。
const PROMPT_MAX_CHARS: usize = 64;
/// 展開したコマンドを探す行数の上限。
const EXPANDED_MAX_ROWS: usize = 64;
/// 描き直したプロンプトとみなす行数の上限。
const PROMPT_MAX_ROWS: usize = 3;
/// プロンプトの末尾によく使う記号。空白を空けて続く文字は、打ったものとみなす。
const PROMPT_ENDS: [char; 5] = ['$', '%', '#', '>', '❯'];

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
    graphemes: bool,
) -> Option<String> {
    if !is_visible(command) {
        return None;
    }
    let (mut lines, mut rows) = (command.split('\n'), screen.split('\n'));
    let row = rows.next()?;
    let (mut typed, rest, end) = read_line(lines.next()?, row, col, cols, false, graphemes)?;
    // PowerShell では、テーマが右側に出したプロンプトの上に、打った文字が重なることがある。
    if !is_apart(rest) && !right.contains(&end) {
        return None;
    }
    for line in lines {
        typed.push('\n');
        typed += &read_continuation(line, rows.next()?, cols, graphemes)?;
    }
    Some(typed)
}

/// `screen` の 2 行目から下で、`command` だけが書かれている所を上から探し、何行目かを返す。
///
/// zsh は、`!!` などを展開すると、展開したコマンドを行頭からもう一度書いて実行する。右側のプロンプトも
/// 続きの印も付かないので、行の全体が、空白の数まで同じ所だけを選ぶ。行末の空白は見えないので比べない。
pub(super) fn expanded(command: &str, screen: &str, cols: usize, graphemes: bool) -> Option<usize> {
    if !is_visible(command) {
        return None;
    }
    let same = |line, row| {
        read_line(line, row, 0, cols, false, graphemes)
            .is_some_and(|(typed, rest, _)| typed == line && rest.trim_start().is_empty())
    };
    // 最後の改行の後は、これから出力を書く行である。
    let screen = screen.strip_suffix('\n').unwrap_or(screen);
    let rows: Vec<_> = screen.split('\n').collect();
    (1..rows.len()).take(EXPANDED_MAX_ROWS).find(|&first| {
        let mut rows = rows[first..].iter();
        command
            .split('\n')
            .all(|line| rows.next().is_some_and(|row| same(line, row)))
    })
}

/// 画面の文字と照らし合わせられるか。
fn is_visible(command: &str) -> bool {
    let hidden = |c: char| c.is_control() && !matches!(c, '\n' | '\t');
    !command.trim().is_empty() && !command.contains(hidden)
}

/// 描き直したプロンプトの始まりからの `screen` で、打った `command` の始まりとみなせる所を、確からしい
/// 順に返す。何行目かと、その行の中のバイト位置の組で表す。
///
/// 描き直したプロンプトの形は分からない。次をどれも満たす所を選ぶ。
///
/// - そこから `command` の 1 行目が見えている。空白の数は、後で `read` が確かめる
/// - 行頭か、空白の後ろにある。空白の前の語は、記号で終わるか、1 文字だけである。`sudo ls` の `ls`
///   は選ばない
/// - 打った文字とみなせる文字が、その前に見えていない。`$ # rm x` の `rm x` は選ばない
/// - その前にあるものが、プロンプトとして長過ぎない
///
/// 行は上から順に見る。下の行には、シェルのフックが同じコマンドを表示することがある。同じ行では
/// 右から順に見る。プロンプトの中にも、コマンドと同じ文字が見えることがある。
pub(super) fn starts<'a>(
    command: &'a str,
    screen: &'a str,
) -> impl Iterator<Item = (usize, usize)> + 'a {
    let visible = |text: &'a str| text.chars().filter(|c| !c.is_whitespace());
    let line = command.split('\n').next().unwrap_or_default();
    let mut typing = None;
    let rows = screen.split('\n').take(PROMPT_MAX_ROWS).enumerate();
    rows.map_while(move |(row, text)| {
        if typing.is_some() {
            return None;
        }
        typing = typing_in(text);
        let last = typing.unwrap_or(text.len());
        let found: Vec<_> = text
            .char_indices()
            .map(|(i, _)| i)
            .chain([text.len()])
            .take(PROMPT_MAX_CHARS)
            .take_while(|&i| i <= last)
            .filter(|&i| {
                let mut shown = visible(&text[i..]);
                may_precede(&text[..i]) && visible(line).all(|c| shown.next() == Some(c))
            })
            .map(|i| (row, i))
            .collect();
        Some(found.into_iter().rev())
    })
    .flatten()
}

/// 描き直したプロンプトの始まりからの `screen` で、打った文字が見え始める所。`starts` と同じ組で返す。
///
/// 打った文字の途中を返さないように、プロンプトの末尾だと言い切れる記号だけを使う。前に何も見えて
/// いない記号と、打つことのない `❯` である。
pub(super) fn typing(screen: &str) -> Option<(usize, usize)> {
    let mut before = String::new();
    for (row, text) in screen.split('\n').take(PROMPT_MAX_ROWS).enumerate() {
        if let Some(start) = typing_in(text) {
            before += text[..start].trim();
            let alone = before.chars().nth(1).is_none();
            return (alone || before.ends_with('❯')).then_some((row, start));
        }
        before += text.trim();
    }
    None
}

/// `row` の中で、プロンプトの末尾の記号と空白の後ろに、打った文字が見え始める所。
fn typing_in(row: &str) -> Option<usize> {
    let mut chars = row.char_indices().take(PROMPT_MAX_CHARS);
    let (start, _) = chars.find(|&(i, c)| {
        let before = &row[..i];
        (c.is_ascii_graphic() || c.is_alphanumeric())
            && before.ends_with(char::is_whitespace)
            && before.trim_end().ends_with(PROMPT_ENDS)
    })?;
    Some(start)
}

/// 行の `before` までがプロンプトで、その後ろから打ったとみなしてよいか。
fn may_precede(before: &str) -> bool {
    let word = before.split_whitespace().next_back().unwrap_or_default();
    before.is_empty()
        || before.ends_with(char::is_whitespace)
            && (word.chars().nth(1).is_none() || !word.ends_with(char::is_alphanumeric))
}

/// 行の残りが、打った文字の続きではないか。右側のプロンプトは、空白を空けて書かれる。
fn is_apart(rest: &str) -> bool {
    rest.is_empty() || rest.starts_with(' ')
}

/// 画面の先頭のセルを占める文字列と幅。次が ASCII なら結合しない。
fn first_cell(text: &str, graphemes: bool) -> Option<(&str, usize)> {
    let c = text.chars().next()?;
    let len = c.len_utf8();
    let width = usize::from(char_width(c));
    let unit = if graphemes && text.as_bytes().get(len).is_some_and(|b| !b.is_ascii()) {
        text.graphemes(true).next()?
    } else {
        &text[..len]
    };
    // 画面と同じく、結合で幅が広がっても最大 2 セル。元の幅は縮めない。
    if width < 2 && unit.len() > len && unit.width() >= 2 {
        return Some((unit, 2));
    }
    Some((unit, width))
}

/// 続きの印の後ろにある `line` を読み取る。印はシェルの設定で変わるので、長さだけを制限する。
fn read_continuation(line: &str, mut row: &str, cols: usize, graphemes: bool) -> Option<String> {
    let (mut col, mut chars) = (0, 0);
    while chars < PROMPT_MAX_CHARS {
        if let Some((typed, rest, _)) = read_line(line, row, col, cols, chars > 0, graphemes)
            && is_apart(rest)
        {
            return Some(typed);
        }
        let (unit, width) = first_cell(row, graphemes)?;
        row = &row[unit.len()..];
        col += width;
        chars += unit.chars().count();
    }
    None
}

/// `row` の先頭から `line` を読み取り、行の残りとその開始列を返す。`after_prompt` は、`row` の前に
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
    graphemes: bool,
) -> Option<(String, &'a str, usize)> {
    let mut typed = String::new();
    loop {
        let text = line.trim_start_matches([' ', '\t']);
        let blanks = &line[..line.len() - text.len()];
        let rest = row.trim_start_matches(' ');
        let mut shown = row.len() - rest.len();
        let Some((unit, width)) = first_cell(text, graphemes) else {
            typed += &blanks[..blanks.len().min(shown)];
            return Some((typed, row, col));
        };
        col += shown;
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
        row = rest.strip_prefix(unit)?;
        typed += unit;
        line = &text[unit.len()..];
        col += width;
    }
}

#[cfg(test)]
mod tests {
    // 幅 20 の画面で、2 セルのプロンプトの後ろから読む。右端の 5 セルには、先に文字があった。
    fn read(command: &str, screen: &str) -> Option<String> {
        super::read(command, screen, 2, 20, 15..20, true)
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
            ("echo hello-12👨‍👩‍👧", "echo hello-12👨‍👩‍👧:34"),
            // 続きの印にある絵文字も 2 セルで数える。
            ("x\n123456789012345日", "x\n👨‍👩‍👧> 123456789012345 日"),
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
    fn an_expanded_command_fills_whole_rows_below_what_was_typed() {
        for (command, screen, row) in [
            ("echo a", "!!             1 I\necho a", Some(1)),
            ("echo  a ", "echo  !$       1 I\necho  a \n+ hook", Some(1)),
            // 打った行が続くか、ほかのフックが先に何かを書いた。
            (
                "a\n\tb",
                "a              1 I\n> \t!!\na\n        b",
                Some(2),
            ),
            ("a\na\nb", "a\na\n!!\na\na\nb", Some(3)),
            // 改行で終わるコマンドは、その改行も見えているときだけ選ぶ。
            ("a", "!!\na\n", Some(1)),
            ("a\n", "!!\na\n", None),
            ("a\n", "!!\n\na\n\n", Some(2)),
            // 右端で折り返した。
            (
                "echo aaaaaaaaaaaaaa日",
                "!!\necho aaaaaaaaaaaaaa日",
                Some(1),
            ),
            // 打った行と、一部だけが同じ行は選ばない。
            ("echo a", "echo a", None),
            ("echo a", "!!\n$ echo a", None),
            ("echo a", "!!\necho a         1 I", None),
            ("echo a", "!!\necho ab", None),
            ("echo a", "!!\necho  a", None),
            ("echo  a", "!!\necho a", None),
            ("a\nb", "!!\na\n> b", None),
            ("a\nb", "!!\na", None),
            ("", "!!\n", None),
            ("a\x1b[m", "!!\na\x1b[m", None),
        ] {
            assert_eq!(
                super::expanded(command, screen, 20, true),
                row,
                "{screen:?}"
            );
        }
        let rows = "\n".repeat(super::EXPANDED_MAX_ROWS);
        assert_eq!(
            super::expanded("a", &format!("{rows}a"), 20, true),
            Some(rows.len())
        );
        assert_eq!(super::expanded("a", &format!("\n{rows}a"), 20, true), None);
    }

    #[test]
    fn a_command_can_start_only_after_what_looks_like_a_prompt() {
        let long = format!("{} ls", "-".repeat(super::PROMPT_MAX_CHARS));
        for (screen, expected) in [
            ("ls", &[(0, 0)][..]),
            ("% ls", &[(0, 2)]),
            ("[12:34] $ ls    1 I", &[(0, 10)]),
            ("λ ls", &[(0, 3)]),
            ("80% main) ❯ ls", &[]),
            ("(80%) ❯ ls", &[(0, 10)]),
            // 同じ行では、右を先にする。
            ("ls ❯ ls", &[(0, 7), (0, 0)]),
            // 行は上から見る。打った文字が見えた行より下は見ない。
            ("~/x main\n❯ ls\n+ ls", &[(1, 4)]),
            ("→ ls\n+ ls", &[(0, 4), (1, 2)]),
            ("\n\n❯ ls", &[(2, 4)]),
            ("\n\n\n❯ ls", &[]),
            // 打った文字の途中からは始まらない。
            ("$ # ls", &[]),
            ("$ sudo ls", &[]),
            ("→ sudo ls", &[]),
            ("→ xls", &[]),
            ("% echo\nls", &[]),
            // 空白の数だけが違うものは、`read` が確かめる。
            ("% l s", &[(0, 2)]),
            (&long, &[]),
        ] {
            let found: Vec<_> = super::starts("ls", screen).collect();
            assert_eq!(found, expected, "{screen:?}");
        }
        // 1 行目が空なら、行の最後から始まる。
        assert_eq!(super::starts("\nls", "% \nls").next(), Some((0, 2)));
    }

    #[test]
    fn typed_text_begins_only_after_a_symbol_that_cannot_be_typed() {
        for (screen, expected) in [
            ("% !!\nls", Some((0, 2))),
            ("\n❯  !!\nls", Some((1, 5))),
            ("~/x main ❯ 日本語", Some((0, 13))),
            ("(80%) main\n❯ ls", Some((1, 4))),
            // 記号より前に何かあれば、打った文字の途中かもしれない。
            ("~/x $ !!", None),
            ("→ echo $ a", None),
            ("→ echo '\n# a'", None),
            ("% ", None),
            ("%ls", None),
            ("→ ls", None),
            ("\n\n\n❯ ls", None),
        ] {
            assert_eq!(super::typing(screen), expected, "{screen:?}");
        }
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
            ("👨‍👩‍👧日", "👨‍👩‍👧 日"),
            ("👨‍👩‍👧日", "👨‍👩‍👦日"),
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
