//! 形の正しくない CSI は、一部だけを実行しない。指示の全体を捨てて、記録に残す。
//!
//! - パラメータが 33 個以上ある。先頭の 32 個だけで実行すると、送った側の意図と違う指示になる
//! - 表示属性（SGR）のほかの指示に、コロンの副引数がある。副引数を別々のパラメータとして読むと、
//!   違う指示になる
//!
//! 捨てた指示は、扱いの記録に「形が正しくない」として残る。件数の数え方も、ここで確かめる。

use hayatty_vt::audit::MAX_AUDIT_RECORDS;
use hayatty_vt::style::attr;
use hayatty_vt::{Color, HistoryConfig, Outcome, SeqKey, Terminal};

fn term(cols: usize, rows: usize) -> Terminal {
    Terminal::new(cols, rows, HistoryConfig::default())
}

fn csi(private: u8, fin: u8) -> SeqKey {
    SeqKey::csi(private, [0; 2], fin)
}

/// `value` を `n` 個、`;` でつないだもの。
fn params(n: usize, value: &str) -> String {
    vec![value; n].join(";")
}

fn malformed(t: &Terminal, key: SeqKey) -> u64 {
    t.unhandled().count(key, Outcome::Malformed)
}

#[test]
fn a_csi_with_more_than_32_parameters_is_dropped_as_a_whole() {
    // 32 個までは、実行する。
    let mut t = term(20, 6);
    t.feed(format!("\x1b[{}mx", params(32, "1")).as_bytes());
    assert_ne!(t.style_of(t.row_cells(0)[0]).attrs & attr::BOLD, 0);
    assert_eq!(t.unhandled().iter().count(), 0);

    // 33 個は、全体を捨てる。先頭の 32 個で実行すると、太字と文字色が付いてしまう。
    let mut t = term(20, 6);
    t.feed(format!("\x1b[31;{}mx", params(32, "1")).as_bytes());
    let style = t.style_of(t.row_cells(0)[0]);
    assert_eq!(style.attrs, 0);
    assert_eq!(style.fg, Color::DEFAULT);
    assert_eq!(malformed(&t, csi(0, b'm')), 1);
    // 実行していないので、指定ごとの件数も残らない。残るのは、シーケンスの 1 件だけである。
    assert_eq!(t.unhandled().iter().count(), 1);
    assert_eq!(t.unhandled().sequences(), 1);
    assert_eq!(t.unhandled().parameters(), 0);

    // カーソルの位置の指定。先頭の 2 個で実行すると、3 行 4 列へ動いてしまう。
    let mut t = term(20, 6);
    t.feed(format!("ab\x1b[3;4;{}H", params(31, "9")).as_bytes());
    assert_eq!(t.cursor(), (0, 2));
    assert_eq!(malformed(&t, csi(0, b'H')), 1);

    // モードの指定。先頭のぶんで実行すると、カーソルを隠して、代替画面へ入ってしまう。
    let mut t = term(20, 6);
    t.feed(format!("\x1b[?1049;{}h", params(32, "25")).as_bytes());
    assert!(!t.alternate_screen());
    t.feed(format!("\x1b[?25;{}l", params(32, "7")).as_bytes());
    assert!(t.modes().cursor_visible);
    assert!(t.autowrap());
    assert_eq!(malformed(&t, csi(b'?', b'h')), 1);
    assert_eq!(malformed(&t, csi(b'?', b'l')), 1);
    // モードごとの件数も残らない。
    assert_eq!(t.unhandled().iter().count(), 2);

    // 消去と、スクロール領域の指定。
    let mut t = term(20, 6);
    t.feed(
        format!(
            "abc\x1b[2;{}J\x1b[2;4;{}r",
            params(32, "0"),
            params(31, "0")
        )
        .as_bytes(),
    );
    assert_eq!(t.row_text(0), "abc");
    assert_eq!(t.scroll_region(), (0, 5));
    assert_eq!(t.cursor(), (0, 3));

    // 最後のパラメータが空でも、33 個に数える（32 個の後ろに `;` がある）。
    let mut t = term(20, 6);
    t.feed(format!("\x1b[{};mx", params(32, "1")).as_bytes());
    assert_eq!(t.style_of(t.row_cells(0)[0]).attrs, 0);
    assert_eq!(malformed(&t, csi(0, b'm')), 1);

    // 捨てた後の指示は、ふつうに実行する。パラメータの数は、指示ごとに数え直す。
    let mut t = term(20, 6);
    t.feed(format!("\x1b[{}m\x1b[1;32mx", params(40, "1")).as_bytes());
    let style = t.style_of(t.row_cells(0)[0]);
    assert_ne!(style.attrs & attr::BOLD, 0);
    assert_eq!(style.fg, Color::indexed(2));
}

#[test]
fn colon_subparameters_are_accepted_only_by_sgr() {
    // 表示属性の指定では、これまでどおり受け付ける。
    let mut t = term(20, 6);
    t.feed(b"\x1b[38:2::10:20:30;4:3mx");
    let style = t.style_of(t.row_cells(0)[0]);
    assert_eq!(style.fg, Color::rgb(10, 20, 30));
    assert_ne!(style.attrs & attr::UNDERLINE, 0);
    assert_eq!(malformed(&t, csi(0, b'm')), 0);

    // カーソルの位置の指定。副引数を別々に読むと、2 行 5 列へ動いてしまう。
    let mut t = term(20, 6);
    t.feed(b"ab\x1b[2:5H");
    assert_eq!(t.cursor(), (0, 2));
    assert_eq!(malformed(&t, csi(0, b'H')), 1);

    // モードの指定。別々に読むと、カーソルを隠して、自動折り返しを無効にしてしまう。
    t.feed(b"\x1b[?25:7l");
    assert!(t.modes().cursor_visible);
    assert!(t.autowrap());
    assert_eq!(malformed(&t, csi(b'?', b'l')), 1);
    t.feed(b"\x1b[?1049:25h");
    assert!(!t.alternate_screen());
    assert_eq!(malformed(&t, csi(b'?', b'h')), 1);

    // 消去、文字の削除、繰り返し、スクロール領域。どれも、何も変えない。
    t.feed(b"cd\x1b[1;1H\x1b[0:2K\x1b[1:2P\x1b[3:1b\x1b[2:4r");
    assert_eq!(t.row_text(0), "abcd");
    assert_eq!(t.cursor(), (0, 0));
    assert_eq!(t.scroll_region(), (0, 5));
    for fin in *b"KPbr" {
        assert_eq!(malformed(&t, csi(0, fin)), 1, "{}", char::from(fin));
    }

    // コロンが先頭や末尾にあるだけでも、副引数である。
    t.feed(b"\x1b[:2C\x1b[2:C");
    assert_eq!(t.cursor(), (0, 0));
    assert_eq!(malformed(&t, csi(0, b'C')), 2);

    // 印や中間バイトの付いた `m` は、表示属性の指定ではない。副引数は受け付けない。
    t.feed(b"\x1b[>4:2m\x1b[1:2 q");
    assert_eq!(malformed(&t, csi(b'>', b'm')), 1);
    assert_eq!(malformed(&t, SeqKey::csi(0, [b' ', 0], b'q')), 1);
    // modifyOtherKeys はセミコロンで区切った場合だけ有効になる。
    assert_eq!(t.modify_other_keys(), 0);
    t.feed(b"\x1b[>4;2m\x1b[2 q");
    assert_eq!(t.modify_other_keys(), 2);
    assert_eq!(
        t.unhandled()
            .count(SeqKey::csi(0, [b' ', 0], b'q'), Outcome::Ignored),
        1
    );

    // 応答の要る問い合わせも、答えない。
    let mut t = term(20, 6);
    t.feed(b"\x1b[6:1n\x1b[0:0c");
    assert!(!t.has_replies());
    assert_eq!(malformed(&t, csi(0, b'n')), 1);
    assert_eq!(malformed(&t, csi(0, b'c')), 1);
}

#[test]
fn the_audit_records_a_dropped_csi_once_as_malformed() {
    let mut t = term(20, 6);
    t.set_audit(true);
    t.feed(format!("\x1b[{}m\x1b[2:5H\x1b[5;2r\x1b[1m", params(33, "1")).as_bytes());
    let records: Vec<(String, Outcome)> = t
        .take_audit()
        .into_iter()
        .map(|r| (r.key.label(), r.outcome))
        .collect();
    let expect = |label: &str, outcome: Outcome| (label.to_string(), outcome);
    assert_eq!(
        records,
        vec![
            // パラメータが多すぎる。指定ごとの記録は無い。
            expect("CSI m", Outcome::Malformed),
            // 表示属性のほかの指示の、副引数。
            expect("CSI H", Outcome::Malformed),
            // 上下が逆のスクロール領域。
            expect("CSI r", Outcome::Malformed),
            // 正しい指示は、指定ごとの記録の後に、シーケンスの記録が来る。
            expect("SGR 1", Outcome::Executed),
            expect("CSI m", Outcome::Executed),
        ]
    );
}

#[test]
fn dropped_sequences_do_not_depend_on_how_the_input_is_split() {
    let inputs = [
        format!("ab\x1b[3;4;{}Hc", params(31, "9")),
        format!("\x1b[31;{}mx\x1b[1my", params(32, "1")),
        format!("\x1b[?1049;{}hz", params(40, "25")),
        "ab\x1b[2:5Hc\x1b[?25:7l\x1b[0:2K".to_string(),
        "ab\x1b[38:5:9mc\x1b[4:3;1md\x1b[5;2r\x1b[2;3re".to_string(),
    ];
    for input in &inputs {
        let input = input.as_bytes();
        let state = |t: &mut Terminal| {
            let mut counts: Vec<(SeqKey, Outcome, u64)> = t.unhandled().iter().collect();
            counts.sort();
            (t.debug_dump(), counts, t.take_audit())
        };
        let mut whole = term(20, 6);
        whole.set_audit(true);
        whole.feed(input);
        let expected = state(&mut whole);
        for cut in 0..=input.len() {
            let mut t = term(20, 6);
            t.set_audit(true);
            t.feed(&input[..cut]);
            t.feed(&input[cut..]);
            assert!(state(&mut t) == expected, "cut={cut}");
        }
        let mut one = term(20, 6);
        one.set_audit(true);
        for b in input {
            one.feed(std::slice::from_ref(b));
        }
        assert!(state(&mut one) == expected);
    }
}

#[test]
fn counts_past_the_limit_of_kinds_are_split_into_sequences_and_parameters() {
    let mut t = term(20, 6);
    // 知らない番号の OSC を、種類の数の上限（1,024）より多く送る。上限までは、種類ごとに数える。
    for i in 0..1100u32 {
        t.feed(format!("\x1b]{};x\x07", 20_000 + i).as_bytes());
    }
    let u = t.unhandled();
    assert_eq!(u.iter().count(), 1024);
    assert_eq!(u.overflow_sequences(), 76);
    assert_eq!(u.overflow_parameters(), 0);
    assert_eq!(u.sequences(), 1100);

    // 上限を超えた後に、新しい種類の、扱えない表示属性を送る。1 つのシーケンスにつき、指定の
    // 1 件と、シーケンスの 1 件が増える。指定の件数は、シーケンスの件数に混ざらない。
    for n in 0..10u32 {
        t.feed(format!("\x1b[{}m", 200 + n).as_bytes());
    }
    let u = t.unhandled();
    assert_eq!(u.overflow_sequences(), 86);
    assert_eq!(u.overflow_parameters(), 10);
    assert_eq!(u.overflow(), 96);
    assert_eq!(u.sequences(), 1110);
    assert_eq!(u.parameters(), 10);
    // 種類ごとの表は、増えていない。
    assert_eq!(u.iter().count(), 1024);

    // 件数を戻すと、まとめて数えたぶんも 0 に戻る。
    t.clear_unhandled();
    assert_eq!(t.unhandled().overflow(), 0);
    assert_eq!(t.unhandled().sequences(), 0);
}

#[test]
fn records_dropped_at_the_audit_limit_are_counted() {
    let mut t = term(20, 6);
    t.set_audit(true);
    assert_eq!(t.counters().audit_dropped, 0);
    // `CSI m` は、指定の記録と、シーケンスの記録の、2 件を残す。取り出さないまま、上限を 6 件
    // 超えるまで送る。
    let sequences = MAX_AUDIT_RECORDS / 2 + 3;
    let chunk = b"\x1b[m".repeat(4096);
    let mut left = sequences;
    while left > 0 {
        let n = left.min(4096);
        t.feed(&chunk[..n * 3]);
        left -= n;
    }
    assert_eq!(t.counters().audit_dropped, 6);
    // 取り出せるのは、上限までである。捨てた数が 0 でないので、全部ではないと分かる。
    assert_eq!(t.take_audit().len(), MAX_AUDIT_RECORDS);
    // 取り出した後は、また残る。捨てた数は、積み上がる（消えない）。
    t.feed(b"\x1b[m");
    assert_eq!(t.take_audit().len(), 2);
    assert_eq!(t.counters().audit_dropped, 6);
}
