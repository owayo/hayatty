//! 大きさを変えると、相手が見えている行だけを折り返し直して、画面の全部を送り直してくる場合。
//!
//! OS 標準の ConPTY がこれに当たる。端末が同じ配置にしていれば、送り直された文字は同じ所に入る。

mod common;

use common::Rng;
use hayatty_vt::{HistoryConfig, Terminal, history::MAX_LINE_CELLS};

/// 端末と、つないだ相手が持つ画面。相手は履歴を知らない。
struct Pair {
    term: Terminal,
    host: Terminal,
}

impl Pair {
    fn new(cols: usize, rows: usize) -> Self {
        let mut term = Terminal::new(cols, rows, HistoryConfig::default());
        term.set_host_reflows(true);
        let host = Terminal::new(cols, rows, HistoryConfig::disabled());
        Self { term, host }
    }

    fn feed(&mut self, text: &str) {
        self.term.feed(text.as_bytes());
        self.host.feed(text.as_bytes());
    }

    /// 両方の大きさを変え、相手の画面を左上から送り直す。折り返した行の後には、改行を送らない。
    fn resize(&mut self, cols: usize, rows: usize) {
        self.term.resize(cols, rows);
        self.host.resize(cols, rows);
        let mut bytes = String::from("\x1b[H");
        for row in 0..rows {
            let text = self.host.row_text(row);
            if self.host.row_meta(row).is_wrapped() {
                bytes += &format!("{text:cols$}");
            } else {
                bytes += &(text + "\x1b[K");
                if row + 1 < rows {
                    bytes += "\r\n";
                }
            }
        }
        let (row, col) = self.host.cursor();
        bytes += &format!("\x1b[{};{}H", row + 1, col + 1);
        // 右端まで書いた後なら、端末も同じように折り返しを待つ。
        if self.host.pending_wrap() {
            bytes.push(self.host.row_text(row).chars().nth(col).unwrap_or(' '));
        }
        self.term.feed(bytes.as_bytes());
    }

    /// 履歴の先頭からカーソルまでの文字。
    fn text(&mut self) -> String {
        let first = hayatty_vt::TextPos {
            line: self.term.history().first_id(),
            cell: 0,
        };
        let end = self.term.cursor_position();
        trimmed(&self.term.extract_text(first, end))
    }
}

/// 行末の空白を除いた文字。送り直しでは、行末の空白は消去に置き換わる。
fn trimmed(text: &str) -> String {
    let lines: Vec<_> = text.split('\n').map(str::trim_end).collect();
    lines.join("\n")
}

fn words(count: usize) -> String {
    (0..count).map(|n| format!("{n:05} ")).collect()
}

const SIZES: [(usize, usize); 8] = [
    (128, 24),
    (80, 30),
    (60, 24),
    (80, 18),
    (200, 50),
    (33, 7),
    (100, 3),
    (81, 24),
];

#[test]
fn a_repaint_by_the_host_overwrites_every_character_with_itself() {
    // 画面に収まる長さ、収まらない長さ、履歴の内部で区切る長さ。
    for count in [100, 500, 3500] {
        for (cols, rows) in SIZES {
            let expected = format!("first\n{}\nlast", words(count));
            let mut pair = Pair::new(80, 24);
            pair.feed(&expected.replace('\n', "\r\n"));
            let context = format!("{count} words, {cols}x{rows}");
            pair.resize(cols, rows);
            assert_eq!(pair.text(), trimmed(&expected), "{context}");
            pair.feed("!");
            pair.resize(80, 24);
            assert_eq!(pair.text(), trimmed(&expected) + "!", "{context} and back");
        }
    }
}

#[test]
fn copies_of_commands_survive_a_repaint_by_the_host() {
    // 長さの上限の間際でも、書き直した行に新しい区切りは付かない。上限を超えた行の区切りは、もう
    // 履歴へ移っている。
    let limit = MAX_LINE_CELLS as usize;
    for len in [100, 3000, limit - 100, limit - 74, limit + 3000] {
        for (cols, rows) in SIZES {
            let mut pair = Pair::new(80, 24);
            let long = "x".repeat(len);
            for (command, output) in [("long", long.as_str()), ("echo next", "next")] {
                pair.feed("\x1b]133;A\x07$ \x1b]133;B\x07");
                pair.feed(&format!("{command}\r\n\x1b]133;C\x07{output}\r\n"));
                pair.feed("\x1b]133;D;0\x07");
            }
            pair.resize(cols, rows);
            let blocks: Vec<_> = pair.term.commands().iter().cloned().collect();
            for (block, output) in blocks.iter().zip([long.as_str(), "next"]) {
                let copied = pair.term.extract_text(block.output, block.end.unwrap());
                assert_eq!(copied, format!("{output}\n"), "{len}, {cols}x{rows}");
            }
        }
    }
}

#[test]
fn a_line_that_grows_between_resizes_is_not_cut_in_the_history() {
    for count in 1..20 {
        let mut pair = Pair::new(64, 4);
        pair.feed("\x1b]133;A\x07$ \x1b]133;B\x07long\r\n\x1b]133;C\x07");
        let mut len = MAX_LINE_CELLS as usize - 1;
        pair.feed(&"x".repeat(len));
        for _ in 0..count {
            // 80 桁では最後の行に収まるので、折り返しも区切りも増えない。
            pair.resize(80, 4);
            pair.feed(&"x".repeat(64));
            pair.resize(64, 4);
            len += 64;
        }
        // 終わりを記録した後で、行の全体が履歴へ移る。
        pair.feed("\x1b]133;D;0\x07\r\n\r\n\r\n\r\n");
        let block = pair.term.commands()[0].clone();
        let copied = pair.term.extract_text(block.output, block.end.unwrap());
        assert_eq!(copied.len(), len, "{count}");
    }
}

#[test]
fn rows_used_again_after_a_resize_are_split_as_usual() {
    let limit = MAX_LINE_CELLS as usize;
    let mut pair = Pair::new(80, 24);
    // 画面の全部の行が、次の行へ続いている。
    pair.feed(&"x".repeat(80 * 24));
    pair.resize(100, 24);
    pair.feed(&format!("\r\n{}\r\nlast", "y".repeat(4 * limit)));
    let ids = pair.term.history().first_id()..pair.term.end_line_id();
    let lens: Vec<_> = ids
        .map(|id| pair.term.logical_line_text(id).unwrap().len())
        .collect();
    assert_eq!(lens.iter().sum::<usize>(), 80 * 24 + 4 * limit + 4);
    assert!(
        lens.len() > 5 && lens.iter().all(|&len| len <= limit),
        "{lens:?}"
    );
}

#[test]
fn text_survives_any_mix_of_output_and_sizes() {
    for seed in 0..60 {
        let mut rng = Rng::new(seed);
        let (cols, rows) = (rng.range(10, 120), rng.range(3, 40));
        let mut pair = Pair::new(cols, rows);
        let mut expected = String::new();
        for step in 0..40 {
            if rng.chance(60) {
                let text = match rng.below(4) {
                    0 => words(rng.range(1, 400)),
                    1 => words(rng.range(1, 10)) + "\n",
                    2 => "\n".into(),
                    _ => format!("{} end\n", rng.below(1000)),
                };
                pair.feed(&text.replace('\n', "\r\n"));
                expected += &text;
            } else {
                pair.resize(rng.range(10, 160), rng.range(2, 50));
            }
            assert_eq!(pair.text(), trimmed(&expected), "seed {seed}, step {step}");
        }
    }
}
