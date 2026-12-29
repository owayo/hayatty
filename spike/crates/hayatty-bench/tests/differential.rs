//! 差分テスト。同じバイト列を hayatty-vt と alacritty_terminal に流し、結果を比べる。
//!
//! 計測に使う入力について、2 つの端末コアが同じ仕事をしていることを確かめる。
//! 比べるのは、画面の文字、カーソルの位置、履歴の行と折り返しの印、画面のセルの色と属性である。

use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::test::TermSize;
use alacritty_terminal::vte::ansi::{Color as AlacColor, NamedColor, Processor};
use hayatty_bench::engines::{
    Alacritty, OursMode, alacritty_history_rows, alacritty_row, feed_alacritty, run_alacritty,
    run_ours,
};
use hayatty_bench::inputs::{Kind, generate};
use hayatty_bench::suite::compare_with_alacritty;
use hayatty_vt::style::attr;
use hayatty_vt::{Color, Terminal};

fn same_color(ours: Color, theirs: AlacColor, default: NamedColor) -> bool {
    match theirs {
        AlacColor::Named(n) if n == default => ours == Color::DEFAULT,
        AlacColor::Named(n) => (n as usize) < 16 && ours == Color::indexed(n as u8),
        AlacColor::Indexed(i) => ours == Color::indexed(i),
        AlacColor::Spec(rgb) => ours == Color::rgb(rgb.r, rgb.g, rgb.b),
    }
}

/// 画面のセルの色と属性を比べる。違いがあれば、最初の 1 つを文字列で返す。
fn first_style_difference(ours: &Terminal, alac: &Alacritty) -> Option<String> {
    for r in 0..ours.rows() {
        let cells = ours.row_cells(r);
        for (c, cell) in cells.iter().enumerate() {
            let theirs = &alac.grid()[Line(r as i32)][Column(c)];
            if theirs
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let style = ours.style_of(*cell);
            let pairs = [
                (attr::BOLD, Flags::BOLD),
                (attr::DIM, Flags::DIM),
                (attr::ITALIC, Flags::ITALIC),
                (attr::UNDERLINE, Flags::UNDERLINE),
                (attr::REVERSE, Flags::INVERSE),
            ];
            let attrs_ok = pairs
                .iter()
                .all(|&(a, f)| (style.attrs & a != 0) == theirs.flags.contains(f));
            let ok = same_color(style.fg, theirs.fg, NamedColor::Foreground)
                && same_color(style.bg, theirs.bg, NamedColor::Background)
                && attrs_ok;
            if !ok {
                return Some(format!(
                    "({r}, {c}): {style:?} / fg={:?} bg={:?} flags={:?}",
                    theirs.fg, theirs.bg, theirs.flags
                ));
            }
        }
    }
    None
}

#[test]
fn generated_inputs_match_alacritty() {
    for kind in Kind::ALL {
        let data = generate(kind, 1_500_000);
        for (cols, rows) in [(120usize, 40usize), (80, 24), (37, 10)] {
            let (_, alac) = run_alacritty(&data, 5_000, cols, rows);
            for mode in [OursMode::Inline, OursMode::Small, OursMode::Off] {
                let (_, mut ours) = run_ours(&data, mode.config(), cols, rows);
                let c = compare_with_alacritty(&mut ours, &alac, 5_000);
                assert!(
                    c.screen_ok && c.cursor_ok,
                    "{kind:?} {cols}x{rows} {mode:?}: {:?}",
                    c.first_difference
                );
                if mode != OursMode::Off {
                    assert!(
                        c.history_ok,
                        "{kind:?} {cols}x{rows} {mode:?}: {:?}",
                        c.first_difference
                    );
                    assert!(
                        c.history_rows >= 2_000,
                        "比べた履歴の行が少ない: {}",
                        c.history_rows
                    );
                }
                assert_eq!(
                    first_style_difference(&ours, &alac),
                    None,
                    "{kind:?} {cols}x{rows}"
                );
            }
        }
    }
}

#[test]
fn shrinking_height_above_a_long_list_matches_alacritty() {
    let mut data = Vec::new();
    for i in 0..30 {
        data.extend_from_slice(format!("line {i:05}\r\n").as_bytes());
    }
    for up in [8, 11, 15] {
        let (_, mut alac) = run_alacritty(&data, 100, 60, 20);
        let (_, mut ours) = run_ours(&data, OursMode::Inline.config(), 60, 20);
        let mut parser = Processor::new();
        let move_up = format!("\x1b[{up}A");
        feed_alacritty(&mut alac, &mut parser, move_up.as_bytes());
        ours.feed(move_up.as_bytes());
        alac.resize(TermSize::new(60, 8));
        ours.resize(60, 8);
        feed_alacritty(&mut alac, &mut parser, b"X");
        ours.feed(b"X");
        // alacritty はカーソルの下を先に切り詰める。画面内の行番号は異なるので、
        // 履歴の先頭から数えた行番号と桁、実際に X が入った行を比べる。
        let (row, col) = ours.cursor();
        let point = alac.grid().cursor.point;
        let ours_line = ours.history().line_count() as usize + row;
        let theirs_line = alacritty_history_rows(&alac) + point.line.0 as usize;
        assert_eq!((ours_line, col), (theirs_line, point.column.0), "up={up}");
        let (theirs, _) = alacritty_row(&alac, point.line.0);
        assert_eq!(ours.row_text(row), theirs, "up={up}");
        assert_eq!(theirs, format!("Xine {:05}", 30 - up));
    }
}

#[test]
fn cursor_addressing_and_erase_match_alacritty() {
    // 計測の入力には出てこないシーケンスも、少しだけ比べておく。
    // ここでは行を折り返させない。折り返した行の続きを消すと、履歴の表示行の数が
    // alacritty_terminal と変わるためである（hayatty-vt は論理行で持つので、空になった続きの行は
    // 表示行として残らない）。
    let mut data = Vec::new();
    for i in 0..600 {
        data.extend_from_slice(
            format!("line {i} \x1b[1;3{}mcolor\x1b[0m text\r\n", i % 8).as_bytes(),
        );
        if i % 7 == 0 {
            // 上へ戻って書き足し、行末を消す。
            data.extend_from_slice(b"\x1b[2A\x1b[10Cpatched\x1b[K\x1b[2B\r");
        }
        if i % 11 == 0 {
            // 離れた位置に書き、行頭からそこまでを消して、最下行へ戻る。
            data.extend_from_slice(b"\x1b[5;20Hat 5,20\x1b[1K\x1b[40;1H");
        }
        if i % 13 == 0 {
            data.extend_from_slice("全角の文字も混ぜる。".as_bytes());
            data.extend_from_slice(b"\x1b[4D\x1b[2X\r\n");
        }
        if i % 17 == 0 {
            data.extend_from_slice(b"\x1b[44m\x1b[2K\x1b[0mafter erase\r\n");
        }
        if i % 29 == 0 {
            // 画面の下半分を消してから、続きを書く。
            data.extend_from_slice(b"\x1b[20;1H\x1b[J\x1b[40;1H");
        }
    }
    for (cols, rows) in [(120usize, 40usize), (61, 40)] {
        let (_, mut ours) = run_ours(&data, OursMode::Inline.config(), cols, rows);
        let (_, alac) = run_alacritty(&data, 10_000, cols, rows);
        let c = compare_with_alacritty(&mut ours, &alac, 10_000);
        assert!(c.all_ok(), "{cols}x{rows}: {:?}", c.first_difference);
        assert!(c.history_rows > 500);
        assert_eq!(first_style_difference(&ours, &alac), None, "{cols}x{rows}");
    }
}

#[test]
fn wrapped_lines_match_alacritty() {
    // 折り返す行。全角文字が右端に入り切らない場面と、右端ちょうどで終わる行を含める。
    let mut data = Vec::new();
    for i in 0..500usize {
        match i % 5 {
            0 => data.extend_from_slice("x".repeat(40 + i).as_bytes()),
            1 => data.extend_from_slice(
                "全角の文字を右端まで書いて折り返す。"
                    .repeat(1 + i % 7)
                    .as_bytes(),
            ),
            2 => {
                data.extend_from_slice(format!("\x1b[3{}m", i % 8).as_bytes());
                data.extend_from_slice("a日本語b".repeat(3 + i % 40).as_bytes());
                data.extend_from_slice(b"\x1b[0m");
            }
            3 => data.extend_from_slice("y".repeat(120 * (1 + i % 3)).as_bytes()),
            _ => data.extend_from_slice(b"short"),
        }
        data.extend_from_slice(b"\r\n");
    }
    for (cols, rows) in [(120usize, 40usize), (80, 24), (33, 12)] {
        let (_, mut ours) = run_ours(&data, OursMode::Inline.config(), cols, rows);
        let (_, alac) = run_alacritty(&data, 20_000, cols, rows);
        let c = compare_with_alacritty(&mut ours, &alac, 20_000);
        assert!(c.all_ok(), "{cols}x{rows}: {:?}", c.first_difference);
        assert!(c.history_rows > 500);
        assert_eq!(first_style_difference(&ours, &alac), None, "{cols}x{rows}");
    }
}
