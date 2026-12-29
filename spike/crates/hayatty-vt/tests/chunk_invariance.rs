//! 入力をどこで分けて渡しても、結果が変わらないこと。
//!
//! 同じバイト列を、まとめて渡した場合と、乱数で決めた位置（UTF-8 の文字の途中や、
//! エスケープシーケンスの途中を含む）で分けて渡した場合とで、画面と履歴の全部を比べる。
//! 端末への問い合わせに対する応答と、シーケンスの扱いの記録も、同じになることを確かめる。

mod common;

use common::{Rng, random_text};
use hayatty_vt::{AuditRecord, Color, HistoryConfig, OSC_MAX_BYTES, Outcome, SeqKey, Terminal};

fn new_term() -> Terminal {
    new_term_with(false)
}

/// `audit` が真なら、全部のシーケンスの扱いを記録する。
fn new_term_with(audit: bool) -> Terminal {
    let mut t = base_term();
    t.set_audit(audit);
    t
}

fn base_term() -> Terminal {
    // ブロックと上限を小さくして、ブロックを閉じる処理、圧縮、破棄まで通す。
    let cfg = HistoryConfig {
        budget_bytes: 24 * 1024,
        block_bytes: 1024,
        keep_raw: 1,
        max_pending: 0,
        cache_blocks: 2,
        spare_blocks: 2,
        ..HistoryConfig::default()
    };
    Terminal::new(40, 12, cfg)
}

fn push_sgr(rng: &mut Rng, out: &mut Vec<u8>) {
    let s = match rng.below(12) {
        0 => "\x1b[0m".to_string(),
        1 => "\x1b[m".to_string(),
        2 => format!("\x1b[{}m", 30 + rng.below(8)),
        3 => format!("\x1b[{};{}m", 90 + rng.below(8), 40 + rng.below(8)),
        4 => format!("\x1b[38;5;{}m", rng.below(256)),
        5 => format!("\x1b[48;5;{}m", rng.below(256)),
        6 => format!(
            "\x1b[38;2;{};{};{}m",
            rng.below(256),
            rng.below(256),
            rng.below(256)
        ),
        7 => format!(
            "\x1b[48;2;{};{};{}m",
            rng.below(4) * 60,
            rng.below(4) * 60,
            rng.below(4) * 60
        ),
        8 => format!("\x1b[{}m", [1, 3, 4, 7, 22, 23, 24, 27][rng.below(8)]),
        9 => format!(
            "\x1b[38:2::{}:{}:{}m",
            rng.below(256),
            rng.below(256),
            rng.below(256)
        ),
        10 => "\x1b[1;3;4;7;38;5;208;48;2;1;2;3m".to_string(),
        _ => "\x1b[39;49m".to_string(),
    };
    out.extend_from_slice(s.as_bytes());
}

/// 画像の列。分割、途中での打ち切り、対応しない指示、画像の場所を表す文字を混ぜる。
fn push_image(rng: &mut Rng, out: &mut Vec<u8>) {
    let id = rng.range(1, 4);
    let s = match rng.below(12) {
        0 => format!("\x1b_Ga=T,U=1,i={id},f=24,s=2,v=1;AQIDBAUG\x1b\\"),
        1 => format!("\x1b_Ga=t,i={id},f=24,s=2,v=1,m=1;AQID\x1b\\"),
        2 => "\x1b_Gm=0;BAUG\x1b\\".to_string(),
        3 => "\x1b_Gm=1,q=1;BA".to_string(),
        4 => format!("\x1b_Ga=T,U=1,i={id},s=1,v=1;AQ*DBA\x1b\\"),
        5 => format!("\x1b_Ga=p,U=1,i={id},p={},c=2,r=1\x1b\\", rng.below(3)),
        6 => format!("\x1b_Ga=d,d={},i={id}\x1b\\", rng.pick(&['i', 'I', 'a'])),
        7 => format!("\x1b_Ga=q,i={id},e=T,U=1,c=2\x1b\\"),
        8 => format!("\x1b_Ga=q,i={id},s=1,v=1,f=24;AAAA\x1b\\"),
        9 => format!("\x1b_Ga=T,i={id},f=100;iVBORw0K\x1b\\"),
        10 => "\x1b_G\x1b\\\x1b_Gx\x1b\\\x1b_".to_string(),
        _ => format!("\x1b[38;5;{id}m\u{10eeee}\u{305}\u{305}\u{10eeee}\u{1d244}\x1b[m"),
    };
    out.extend_from_slice(s.as_bytes());
}

/// 文字、制御文字、エスケープシーケンス、壊れた入力を混ぜたバイト列を作る。
fn random_stream(rng: &mut Rng, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 6000);
    while out.len() < len {
        match rng.below(100) {
            0..=29 => {
                let n = rng.range(1, 40);
                out.extend_from_slice(random_text(rng, n, 100, false).as_bytes());
            }
            30..=44 => {
                let n = rng.range(1, 20);
                out.extend_from_slice(random_text(rng, n, 30, true).as_bytes());
            }
            45..=56 => out.extend_from_slice(b"\r\n"),
            57 => out.push(b'\n'),
            58 => out.push(b'\r'),
            59 => out.push(0x08),
            60 => out.push(b'\t'),
            61..=72 => push_sgr(rng, &mut out),
            73..=78 => {
                let s = match rng.below(6) {
                    0 => format!("\x1b[{};{}H", rng.below(15), rng.below(45)),
                    1 => format!("\x1b[{}A", rng.below(5)),
                    2 => format!("\x1b[{}B", rng.below(5)),
                    3 => format!("\x1b[{}C", rng.below(20)),
                    4 => format!("\x1b[{}D", rng.below(20)),
                    _ => format!("\x1b[{}G", rng.below(45)),
                };
                out.extend_from_slice(s.as_bytes());
            }
            79..=82 => {
                let s = match rng.below(4) {
                    0 => format!("\x1b[{}K", rng.below(3)),
                    1 => format!("\x1b[{}J", rng.below(3)),
                    2 => format!("\x1b[{}X", rng.below(10)),
                    _ => "\x1b[K".to_string(),
                };
                out.extend_from_slice(s.as_bytes());
            }
            83..=84 => {
                // 短い OSC。終端は BEL か ST。
                out.extend_from_slice(b"\x1b]0;");
                out.extend_from_slice(random_text(rng, 12, 60, false).as_bytes());
                out.extend_from_slice(if rng.chance(50) { b"\x07" } else { b"\x1b\\" });
            }
            85 => {
                // 上限を超える OSC と、ちょうど上限の OSC。長いので、たまにだけ入れる。
                if rng.chance(15) {
                    let n = if rng.chance(50) {
                        OSC_MAX_BYTES + rng.range(1, 300)
                    } else {
                        OSC_MAX_BYTES
                    };
                    out.extend_from_slice(b"\x1b]");
                    out.extend(std::iter::repeat_n(b'z', n));
                    out.push(0x07);
                } else {
                    out.extend_from_slice(b"\x1b]2;short\x07");
                }
            }
            86 => {
                // 端末への問い合わせ。応答が要るものと、答えないものを混ぜる。
                let queries: &[&[u8]] = &[
                    b"\x1bP1$r0;1m\x1b\\",
                    b"\x1b[6n",
                    b"\x1b[5n",
                    b"\x1b[?6n",
                    b"\x1b[c",
                    b"\x1b[>c",
                    b"\x1b[>0q",
                    b"\x1b[?25$p",
                    b"\x1b[?2026$p",
                    b"\x1b[?9001$p",
                    b"\x1b[20$p",
                    b"\x1b]11;?\x1b\\",
                    b"\x1b]10;?\x07",
                    b"\x1b]4;7;?\x07",
                    b"\x1b]52;c;?\x07",
                    b"\x1b[18t",
                    b"\x1b[14t",
                    b"\x1b[21t",
                    b"\x1b[?996n",
                    b"\x1b[?u",
                    b"\x1bP$qm\x1b\\",
                    b"\x1bP+q544e\x1b\\",
                    b"\x1bZ",
                ];
                out.extend_from_slice(rng.pick(queries));
            }
            87 => out.extend_from_slice(b"\x1b[?25l\x1b[?1049h\x1b[>1u\x1b[4 q\x1b(B"),
            88..=89 => {
                // 正しくない UTF-8。
                let bad: &[&[u8]] = &[
                    b"\x80",
                    b"\xc0\xaf",
                    b"\xe3\x81",
                    b"\xed\xa0\x80",
                    b"\xf0\x9f\x98",
                    b"\xf5\x80",
                    b"\xe3",
                    b"\xff\xfe",
                    b"\xf4\x90\x80\x80",
                ];
                out.extend_from_slice(rng.pick(bad));
            }
            90 => {
                // 終わりの無いシーケンスと、打ち切り。
                let cut: &[&[u8]] = &[
                    b"\x1b[3",
                    b"\x1b[38;5",
                    b"\x1b",
                    b"\x1b]0;abc",
                    b"\x1b[1;\x18",
                    b"\x1bP\x1a",
                ];
                out.extend_from_slice(rng.pick(cut));
            }
            91 | 97 => {
                let s = match rng.below(24) {
                    0 => format!("\x1b[{};{}r", rng.range(1, 5), rng.range(6, 12)),
                    1 => "\x1b[r".to_string(),
                    2 => "\x1bD".to_string(),
                    3 => "\x1bM".to_string(),
                    4 => format!("\x1b[{}S", rng.below(3)),
                    5 => format!("\x1b[{}T", rng.below(3)),
                    // 文字と行の挿入・削除、繰り返し、タブ位置の移動。
                    6 => format!("\x1b[{}@", rng.below(6)),
                    7 => format!("\x1b[{}P", rng.below(6)),
                    8 => format!("\x1b[{}L", rng.below(3)),
                    9 => format!("\x1b[{}M", rng.below(3)),
                    10 => format!("\x1b[{}b", rng.below(6)),
                    11 => format!("\x1b[{}I\x1b[{}Z", rng.below(3), rng.below(3)),
                    // 代替画面への出入り。
                    12 => "\x1b[?1049h".to_string(),
                    13 => "\x1b[?1049l".to_string(),
                    14 => "\x1b[?1047h".to_string(),
                    15 => (if rng.chance(50) {
                        "\x1b[?47h"
                    } else {
                        "\x1b[?47l"
                    })
                    .to_string(),
                    16 => "\x1b[?1047l".to_string(),
                    // 形の正しくない CSI。パラメータが 33 個以上あるものと、表示属性のほかの指示の
                    // 副引数。どちらも、指示の全体を捨てる。
                    17 => format!("\x1b[{}H", vec!["2"; rng.range(33, 40)].join(";")),
                    18 => format!("\x1b[{}m", vec!["1"; rng.range(30, 36)].join(";")),
                    19 => (*rng.pick(&[
                        "\x1b[2:3H",
                        "\x1b[?25:7l",
                        "\x1b[1:2K",
                        "\x1b[3:1b",
                        "\x1b[>4:2m",
                    ]))
                    .to_string(),
                    // 上下が逆か同じになる、スクロール領域の指定。
                    20 => {
                        let top = rng.range(1, 12);
                        format!("\x1b[{top};{}r", rng.range(1, top))
                    }
                    // カーソルを上下に動かす制御文字（VT、FF）と、次の行の先頭へ移る指示（NEL）。
                    21 => (if rng.chance(50) { "\x0b" } else { "\x0c" }).to_string(),
                    22 => "\x1bE".to_string(),
                    // 回数の多い繰り返し。
                    _ => format!("\x1b[{}b", rng.below(120)),
                };
                out.extend_from_slice(s.as_bytes());
            }
            92 => out.extend_from_slice(if rng.chance(50) {
                b"\x1b[?7l"
            } else {
                b"\x1b[?7h"
            }),
            93 => out.extend_from_slice(if rng.chance(50) { b"\x1b7" } else { b"\x1b8" }),
            94 if rng.chance(60) => push_image(rng, &mut out),
            94 => out.extend_from_slice("👨\u{200D}👩\u{200D}👧☀\u{FE0F}e\u{0301}".as_bytes()),
            95 => {
                for _ in 0..rng.range(1, 4) {
                    out.push(rng.below(256) as u8);
                }
            }
            96 => out.extend_from_slice(if rng.chance(50) {
                b"\x1b[20h"
            } else {
                b"\x1b[20l"
            }),
            _ => {
                // 何度も折り返す長い行。
                let n = rng.range(80, 400);
                out.extend_from_slice(random_text(rng, n, 70, false).as_bytes());
            }
        }
    }
    out
}

/// 比べる状態。画面と履歴、OSC の件数、応答、実行しなかったシーケンスの件数、扱いの記録。
type State = (
    String,
    u64,
    u64,
    Vec<u8>,
    Vec<(SeqKey, Outcome, u64)>,
    Vec<AuditRecord>,
);

fn state_of(t: &mut Terminal) -> State {
    let mut unhandled: Vec<(SeqKey, Outcome, u64)> = t.unhandled().iter().collect();
    unhandled.sort();
    (
        t.debug_dump(),
        t.counters().osc_accepted,
        t.counters().osc_dropped,
        t.take_replies(),
        unhandled,
        t.take_audit(),
    )
}

#[test]
fn splitting_the_input_anywhere_gives_the_same_result() {
    for seed in 0..24u64 {
        let mut rng = Rng::new(0xC0FFEE + seed);
        let data = random_stream(&mut rng, 30_000);

        let mut whole = new_term();
        whole.feed(&data);
        let expected = state_of(&mut whole);

        for max_chunk in [1usize, 2, 3, 7, 16, 61, 4096] {
            let mut t = new_term();
            let mut pos = 0;
            while pos < data.len() {
                let n = rng.range(1, max_chunk).min(data.len() - pos);
                t.feed(&data[pos..pos + n]);
                pos += n;
            }
            let got = state_of(&mut t);
            assert_eq!(got.1, expected.1, "seed={seed} max_chunk={max_chunk}");
            assert_eq!(got.2, expected.2, "seed={seed} max_chunk={max_chunk}");
            assert!(
                got.0 == expected.0,
                "seed={seed} max_chunk={max_chunk}: 画面か履歴が違う"
            );
            assert_eq!(got.3, expected.3, "seed={seed} max_chunk={max_chunk}: 応答");
            assert_eq!(got.4, expected.4, "seed={seed} max_chunk={max_chunk}: 件数");
        }
        assert!(!expected.3.is_empty(), "seed={seed}: 応答が 1 つも無い");
    }
}

#[test]
fn recording_every_sequence_does_not_change_the_result() {
    // 扱いの記録を残す版と残さない版は、SGR の処理が別になっている。結果が同じことを確かめる。
    for seed in 0..12u64 {
        let mut rng = Rng::new(0xA0D17 + seed);
        let data = random_stream(&mut rng, 30_000);

        let mut plain = new_term_with(false);
        plain.feed(&data);
        let expected = state_of(&mut plain);
        assert!(expected.5.is_empty());

        let mut whole = new_term_with(true);
        whole.feed(&data);
        let audited = state_of(&mut whole);
        assert!(audited.0 == expected.0, "seed={seed}: 画面か履歴が違う");
        assert_eq!(audited.3, expected.3, "seed={seed}: 応答");
        assert_eq!(audited.4, expected.4, "seed={seed}: 件数");
        assert!(audited.5.len() > 200, "seed={seed}: {}", audited.5.len());
        // 実行しなかったシーケンスの件数は、記録から数え直したものと一致する。
        let mut from_audit: std::collections::BTreeMap<(SeqKey, Outcome), u64> = Default::default();
        for r in &audited.5 {
            if r.outcome != Outcome::Executed {
                *from_audit.entry((r.key, r.outcome)).or_insert(0) += 1;
            }
        }
        let from_audit: Vec<(SeqKey, Outcome, u64)> = from_audit
            .into_iter()
            .map(|((k, o), n)| (k, o, n))
            .collect();
        assert_eq!(from_audit, audited.4, "seed={seed}");

        // 記録も、分け方で変わらない。
        for max_chunk in [1usize, 5, 64] {
            let mut t = new_term_with(true);
            let mut pos = 0;
            while pos < data.len() {
                let n = rng.range(1, max_chunk).min(data.len() - pos);
                t.feed(&data[pos..pos + n]);
                pos += n;
            }
            assert!(
                state_of(&mut t) == audited,
                "seed={seed} max_chunk={max_chunk}"
            );
        }
    }
}

#[test]
fn every_split_position_of_a_short_stream_gives_the_same_result() {
    // 短い入力では、分ける位置を全部試す。
    let mut rng = Rng::new(0x5EED);
    for _ in 0..40 {
        let data = random_stream(&mut rng, 300);
        let data = &data[..data.len().min(700)];
        let mut whole = new_term();
        whole.feed(data);
        let expected = state_of(&mut whole);
        for cut in 0..=data.len() {
            let mut t = new_term();
            t.feed(&data[..cut]);
            t.feed(&data[cut..]);
            assert!(state_of(&mut t) == expected, "cut={cut}");
        }
    }
}

#[test]
fn empty_input_is_accepted() {
    let mut t = new_term();
    t.feed(b"");
    t.feed(b"a");
    t.feed(b"");
    assert_eq!(t.row_text(0), "a");
}

#[test]
fn widening_a_grapheme_at_the_bottom_preserves_the_next_style() {
    for (base, suffix) in [('❤', '\u{fe0f}'), ('🇯', '🇵'), ('✌', '🏽')] {
        // 画面全体の下端と、画面の一部だけをスクロールする領域の下端。
        for (rows, region) in [(3, ""), (4, "\x1b[2;3r")] {
            let input = format!("{region}\x1b[3;10H\x1b[32m{base}\x1b[31m{suffix}RED");
            let feed = |chunk| {
                let mut t = Terminal::new(10, rows, HistoryConfig::default());
                for bytes in input.as_bytes().chunks(chunk) {
                    t.feed(bytes);
                }
                assert_eq!(t.row_text(2), format!("{base}{suffix}RED"));
                for (col, color) in [2, 2, 1, 1, 1].into_iter().enumerate() {
                    assert_eq!(t.style_of(t.row_cells(2)[col]).fg, Color::indexed(color));
                }
                state_of(&mut t)
            };
            assert_eq!(feed(input.len()), feed(1), "{input:?}");
        }
    }
}

#[test]
fn mixed_two_byte_runs_match_byte_at_a_time() {
    let cases: &[&[u8]] = &[
        "Пример 2 café\r\nΓειά σου!\x1b[4b\r\néΩЯx\x1b[2b\r\nüΒйz\r\n".as_bytes(),
        "日界語文\r\x1b[C\x1b[31mЯé\x1b[0mΩ\x1b[4hαZ\x1b[4l".as_bytes(),
        "ab日本語\x1b[4GЖé!πß\r\n中日中日\x1b[2GéαβЖεζ".as_bytes(),
        "\x1b[?7léàŁαβξηЗчЯ56\x1b[?7hêΓε\r\nПривет\x1b[6n".as_bytes(),
        "👩‍©Aα\u{301}Жβ\u{0483}й\u{ad}ñ\u{7ff}ü👋🏽Σ".as_bytes(),
        "\x1b[?2027l🐈‍⬛à€é\x1b[?2027hकाआΩ🇯🇵µə".as_bytes(),
        b"\xc3\xa9\x7f\xc2\x91\xc3\xb1\xc0\x80\xce\xbb\xc2\x1b[2b\xc3\xa9\xdf",
        b"\xce\x91\xc3B\xd1\x83\xe2\x80\xd0\x94\xff\xc3\xb1\xc1\xaf\x1b[6n",
    ];
    check_every_split_against_single_bytes(cases);
}

#[test]
fn mixed_three_byte_runs_match_byte_at_a_time() {
    check_every_split_against_single_bytes(&[
        "\x1b[1;31m項1件2行\x1b[44m値=42 件\x1b[m\r\n字1字\x1b[2b\r\n末2行\x1b[6n".as_bytes(),
        "字1234字a字12345字b字123456字c字12345678字".as_bytes(),
        "字12345678901234567890字a\x1b[3b字12345678901234567Z".as_bytes(),
        "日本語文\r\x1b[C字1字\r\x1b[4h字2字\x1b[4l".as_bytes(),
        "\x1b[?7l字12345字6行\x1b[?7h\r\n字1─\x1b[2b".as_bytes(),
        "\x1b(0字lqk字x字\x1b(B字q字\x1b*0\x1bN字q字".as_bytes(),
        "字1\u{fe0f}\u{20e3}字a\u{3099}\x1b[2bか\u{3099}字1文".as_bytes(),
        "字x\u{200d}👩字a\u{093e}字2가字aé字\u{7f}1字".as_bytes(),
        b"\xe5\xad\x971\xe0\x80\x80\xe5\xad\x97x\xed\xa0\x80\x1b[6n",
        b"\xe5\xad\x97A\xe3\x81!\xe5\xad\x972\xe3\x1b[2b\xe5\xad\x97B\xe3",
    ]);
}

fn check_every_split_against_single_bytes(cases: &[&[u8]]) {
    for &bytes in cases {
        let make = || {
            Terminal::new(
                8,
                2,
                HistoryConfig {
                    block_bytes: 128,
                    keep_raw: 0,
                    ..Default::default()
                },
            )
        };
        let mut scalar = make();
        for b in bytes {
            scalar.feed(std::slice::from_ref(b));
        }
        let expected = state_of(&mut scalar);
        for cut in 0..=bytes.len() {
            let mut t = make();
            t.feed(&bytes[..cut]);
            t.feed(&bytes[cut..]);
            assert_eq!(state_of(&mut t), expected, "{bytes:?} at {cut}");
        }
    }
}
