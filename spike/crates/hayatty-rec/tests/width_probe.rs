//! 調査用。文字の幅が、hayatty-vt と alacritty_terminal で同じかを見る。
//!
//! 環境変数 `WIDTH_PROBE_FILE` に、符号位置（16 進）を並べたファイルの場所を渡す。渡さなければ、
//! 何もしない。違いがあっても、試験は失敗にしない。違う文字を表示するだけである。
//!
//! ```text
//! $env:WIDTH_PROBE_FILE = 'C:\temp\chars.txt'; cargo test -p hayatty-rec --test width_probe -- --nocapture
//! ```

use hayatty_rec::tracker::{AlacrittyTracker, HayattyTracker, Tracker};

/// 文字を組み合わせた並びの幅。ConPTY の数え方（`hayatty-ptyprobe` の表）と見比べるためのもの。
#[test]
fn widths_of_combined_sequences() {
    let cases = [
        ("ハート + VS16", "\u{2764}\u{FE0F}"),
        (
            "ZWJ でつないだ家族",
            "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}",
        ),
        ("国旗", "\u{1F1EF}\u{1F1F5}"),
        ("e + 結合アクセント", "e\u{0301}"),
        ("か + 結合濁点", "か\u{3099}"),
    ];
    for (name, seq) in cases {
        let input = format!("X{seq}Y");
        let mut a = AlacrittyTracker::new(40, 5, true);
        let mut h = HayattyTracker::new(40, 5);
        a.feed(input.as_bytes());
        h.feed(input.as_bytes());
        println!(
            "{name}: hayatty-vt {} 桁 / alacritty_terminal {} 桁",
            h.cursor().1 as i64 - 2,
            a.cursor().1 as i64 - 2
        );
    }
}

#[test]
fn widths_of_the_listed_characters() {
    let Ok(path) = std::env::var("WIDTH_PROBE_FILE") else {
        return;
    };
    let text = std::fs::read_to_string(&path).expect("一覧を読める");
    let (mut seen, mut differ) = (0u32, 0u32);
    for token in text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
    {
        let hex = token.trim_start_matches("0x").trim_start_matches("U+");
        let Some(c) = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32) else {
            println!("読めない: {token}");
            continue;
        };
        // 「X、調べる文字、Y」を書いた後のカーソルの桁から、文字の幅を求める。
        let input = format!("X{c}Y");
        let mut a = AlacrittyTracker::new(40, 5, true);
        let mut h = HayattyTracker::new(40, 5);
        a.feed(input.as_bytes());
        h.feed(input.as_bytes());
        let (aw, hw) = (a.cursor().1 as i64 - 2, h.cursor().1 as i64 - 2);
        seen += 1;
        if aw != hw {
            differ += 1;
            println!(
                "U+{:04X} {c}: alacritty_terminal {aw} 桁 / hayatty-vt {hw} 桁",
                c as u32
            );
        }
    }
    println!("調べた文字 {seen} 個、幅が違う文字 {differ} 個");
}

/// 記録に出てくる ASCII 以外の文字の全部で、幅が 2 つの端末で同じかを見る。
///
/// 環境変数 `WIDTH_PROBE_RECORDINGS` に、記録（`.hrec`）のあるディレクトリを渡す。
#[test]
fn widths_of_the_characters_in_the_recordings() {
    use std::collections::BTreeSet;

    let Ok(dir) = std::env::var("WIDTH_PROBE_RECORDINGS") else {
        return;
    };
    let mut chars: BTreeSet<char> = BTreeSet::new();
    let mut files = 0u32;
    for entry in std::fs::read_dir(&dir)
        .expect("ディレクトリを読める")
        .flatten()
    {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "hrec") {
            continue;
        }
        let rec = hayatty_rec::format::Recording::open(&path).expect("記録を読める");
        let mut all = Vec::new();
        for (_, bytes) in rec.outputs() {
            all.extend_from_slice(bytes);
        }
        chars.extend(
            String::from_utf8_lossy(&all)
                .chars()
                .filter(|c| !c.is_ascii() && *c != char::REPLACEMENT_CHARACTER),
        );
        files += 1;
    }
    let mut differ = 0u32;
    for &c in &chars {
        let input = format!("X{c}Y");
        let mut a = AlacrittyTracker::new(40, 5, true);
        let mut h = HayattyTracker::new(40, 5);
        a.feed(input.as_bytes());
        h.feed(input.as_bytes());
        let (aw, hw) = (a.cursor().1 as i64 - 2, h.cursor().1 as i64 - 2);
        if aw != hw {
            differ += 1;
            println!(
                "U+{:04X} {c}: alacritty_terminal {aw} 桁 / hayatty-vt {hw} 桁",
                c as u32
            );
        }
    }
    println!(
        "記録 {files} 個、ASCII 以外の文字 {} 種類、幅が違う文字 {differ} 種類",
        chars.len()
    );
}

/// 採り終えた記録を流し直して、出てはいけない文字列（確認の問いかけの文言）が、どこかの時点で
/// 画面に出ていたかを調べる。読み取り 1 回ぶんを流すたびに、画面を調べる。
///
/// 環境変数: `FORBID_PROBE_DIR`（記録のあるディレクトリ）、`FORBID_PROBE_STRINGS`（調べる文字列。
/// `|` で区切る）。見つけた箇所は、記録の名前、通し番号、時刻だけを表示する。画面の中身は出さない。
#[test]
fn forbidden_strings_in_finished_recordings() {
    use hayatty_rec::format::{EventBody, Recording};

    let (Ok(dir), Ok(strings)) = (
        std::env::var("FORBID_PROBE_DIR"),
        std::env::var("FORBID_PROBE_STRINGS"),
    ) else {
        return;
    };
    let needles: Vec<&str> = strings.split('|').filter(|s| !s.is_empty()).collect();
    let hit = |rows: &[String]| -> Option<usize> {
        needles.iter().position(|needle| {
            rows.iter().any(|row| row.contains(needle))
                || rows.windows(2).any(|pair| {
                    !pair[0].is_empty()
                        && !pair[1].is_empty()
                        && (format!("{}{}", pair[0], pair[1]).contains(needle)
                            || format!("{} {}", pair[0], pair[1]).contains(needle))
                })
        })
    };
    let (mut files, mut found) = (0u32, 0u32);
    for entry in std::fs::read_dir(&dir)
        .expect("ディレクトリを読める")
        .flatten()
    {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "hrec") {
            continue;
        }
        let rec = Recording::open(&path).expect("記録を読める");
        let (cols, rows) = (rec.header.cols(), rec.header.rows());
        // alacritty_terminal は、同期出力の枠の中身をためてから反映する。hayatty-vt は、すぐ反映する。
        // 枠の途中の画面も見るために、両方で調べる。
        let mut a = AlacrittyTracker::new(cols, rows, false);
        let mut h = HayattyTracker::new(cols, rows);
        let (mut checks, mut hits) = (0u64, 0u32);
        for e in &rec.events {
            match &e.body {
                EventBody::Output(bytes) => {
                    a.feed(bytes);
                    h.feed(bytes);
                    checks += 1;
                    let which = hit(&a.screen_rows()).or_else(|| hit(&h.screen_rows()));
                    if let Some(n) = which {
                        hits += 1;
                        if hits <= 3 {
                            println!(
                                "  {}: 通し番号 {}、{:.3} 秒、{} 番目の文字列",
                                path.file_name().unwrap().to_string_lossy(),
                                e.seq,
                                rec.nanos_since_start(e.qpc) as f64 / 1e9,
                                n + 1
                            );
                        }
                    }
                }
                EventBody::Resize { cols, rows } => {
                    a.resize(*cols, *rows);
                    h.resize(*cols, *rows);
                }
                _ => {}
            }
        }
        println!(
            "{}: 画面を調べた回数 {checks}、文字列があった回数 {hits}",
            path.file_name().unwrap().to_string_lossy()
        );
        files += 1;
        found += hits;
    }
    println!("記録 {files} 個、文字列があった回数の合計 {found}");
}

/// 折り返して「次の行へ続く印」が付いた行に、右端ちょうどまでの中身を上書きする。
/// 上書きの後に、印が残るかを、2 つの端末で見る。表示するだけで、失敗にはしない。
#[test]
fn a_rewritten_full_width_row_and_its_wrap_flag() {
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::index::{Column, Line};
    use alacritty_terminal::term::cell::Flags;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::term::{Config, Term};
    use alacritty_terminal::vte::ansi::Processor;

    let (cols, rows) = (10usize, 4usize);
    let cases: [(&str, &[u8]); 5] = [
        // 0 行が折り返す。その後、0 行を右端ちょうどまで上書きして、改行する。
        ("上書きして CR LF", b"0123456789X\x1b[1;1Habcdefghij\r\n"),
        // 同じ。改行の代わりに、カーソルを置き直す。
        ("上書きして CUP", b"0123456789X\x1b[1;1Habcdefghij\x1b[3;1H"),
        // 右端のセルには触れない上書き。
        ("右端の手前まで上書き", b"0123456789X\x1b[1;1Habcdefghi\r\n"),
        // 行末まで消去する。
        ("行末まで消去", b"0123456789X\x1b[1;1Habc\x1b[K\r\n"),
        // 上書きの後、続けて書いて、もう一度折り返す。
        (
            "上書きして、もう一度折り返す",
            b"0123456789X\x1b[1;1HabcdefghijY",
        ),
    ];
    for (name, input) in cases {
        let mut h = hayatty_vt::Terminal::new(cols, rows, hayatty_vt::HistoryConfig::disabled());
        let mut a = Term::new(Config::default(), &TermSize::new(cols, rows), VoidListener);
        let mut parser: Processor = Processor::new();
        h.feed(input);
        parser.advance(&mut a, input);
        let hw = h.row_meta(0).is_wrapped();
        let aw = a.grid()[Line(0)][Column(cols - 1)]
            .flags
            .contains(Flags::WRAPLINE);
        println!(
            "{name}: 0 行の印は hayatty-vt {hw} / alacritty_terminal {aw}{}",
            if hw == aw { "" } else { "  ← 違う" }
        );
    }
}

/// 制御文字を、見える形にする。
fn visible(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .chars()
        .map(|c| match c {
            '\x1b' => '␛',
            '\r' => '␍',
            '\n' => '␊',
            '\x07' => '␇',
            c => c,
        })
        .collect()
}

/// 出力のバイト列を 1 バイトずつ 2 つの端末に流し、「次の行へ続く印」が初めて食い違う所を探す。
///
/// 環境変数: `WRAP_PROBE_FILE`（出力だけをつなげたファイル。`hayatty-rec dump --output-to` で作る）、
/// `WRAP_PROBE_COLS`、`WRAP_PROBE_ROWS`、`WRAP_PROBE_BYTES`（先頭から何バイトまで見るか）。
#[test]
fn where_the_wrap_flags_first_differ() {
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::index::{Column, Line};
    use alacritty_terminal::term::cell::Flags;
    use alacritty_terminal::term::test::TermSize;
    use alacritty_terminal::term::{Config, Term};
    use alacritty_terminal::vte::ansi::Processor;

    let Ok(path) = std::env::var("WRAP_PROBE_FILE") else {
        return;
    };
    let number = |name: &str, default: usize| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    };
    let (cols, rows) = (
        number("WRAP_PROBE_COLS", 120),
        number("WRAP_PROBE_ROWS", 40),
    );
    let bytes = std::fs::read(&path).expect("出力を読める");
    let limit = number("WRAP_PROBE_BYTES", bytes.len()).min(bytes.len());

    let mut h = hayatty_vt::Terminal::new(cols, rows, hayatty_vt::HistoryConfig::disabled());
    let mut a = Term::new(Config::default(), &TermSize::new(cols, rows), VoidListener);
    let mut parser: Processor = Processor::new();
    // 同期出力の枠の中では、alacritty_terminal は反映を遅らせる。枠の外でだけ比べる。
    let mut in_frame = false;
    let (mut found, mut compared) = (0u32, 0u64);
    for i in 0..limit {
        h.feed(&bytes[i..=i]);
        parser.advance(&mut a, &bytes[i..=i]);
        let seen = &bytes[..=i];
        if seen.ends_with(b"\x1b[?2026h") {
            in_frame = true;
        } else if seen.ends_with(b"\x1b[?2026l") {
            in_frame = false;
        }
        if in_frame {
            continue;
        }
        compared += 1;
        for r in 0..rows {
            let hw = h.row_meta(r).is_wrapped();
            let aw = a.grid()[Line(r as i32)][Column(cols - 1)]
                .flags
                .contains(Flags::WRAPLINE);
            if hw != aw {
                found += 1;
                let from = i.saturating_sub(100);
                println!(
                    "{} バイト目の後、{r} 行で食い違う: hayatty-vt {hw} / alacritty_terminal {aw}",
                    i + 1
                );
                println!("  直前の 100 バイト: {}", visible(&bytes[from..=i]));
                println!(
                    "  次の 40 バイト: {}",
                    visible(&bytes[i + 1..(i + 41).min(bytes.len())])
                );
                println!(
                    "  カーソル: hayatty-vt {:?}（保留 {}） / alacritty_terminal ({}, {})",
                    h.cursor(),
                    h.pending_wrap(),
                    a.grid().cursor.point.line.0,
                    a.grid().cursor.point.column.0
                );
                println!("  hayatty-vt の行: {:?}", h.row_text(r).trim_end());
                break;
            }
        }
        if found > 0 {
            break;
        }
    }
    println!(
        "比べた時点 {compared} 個。食い違いは{}",
        if found > 0 {
            "、上のとおり（最初の 1 つで打ち切った）"
        } else {
            "無かった"
        }
    );
}
