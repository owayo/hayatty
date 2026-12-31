//! 長いログをフィルタで開いたまま、追記とスクロールで読み直す量を確かめる。
use super::*;
use hayatty_vt::HistoryConfig;

const BEGIN: &[u8] = b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07";
const ROWS: usize = 36;

fn ascii(i: usize) -> String {
    format!(
        "{i:06} INFO worker-{:02} request finished in {:4} ms, status 200, {:6} bytes sent to the client\r\n",
        i % 16,
        i * 7 % 900,
        i * 31 % 400_000
    )
}

fn japanese(i: usize) -> String {
    format!(
        "{i:06} 情報 処理{:02} 要求を {:4} ミリ秒で完了しました。状態は 200、クライアントへ {:6} バイトを送信済み\r\n",
        i % 16,
        i * 7 % 900,
        i * 31 % 400_000
    )
}

// 119 桁の後ろの絵文字は右端に入らず、次の表示行に移る。
fn emoji(i: usize, wide: bool) -> String {
    let body = if wide {
        "日本語の行".repeat(12)[..56 * 3].to_owned() + "a"
    } else {
        "x".repeat(113)
    };
    format!("{i:06}{body}👍\r\n")
}

fn log(count: usize, line: fn(usize) -> String) -> (Terminal, CommandBlock) {
    let mut t = Terminal::new(
        120,
        40,
        HistoryConfig {
            budget_bytes: 512 * 1024 * 1024,
            ..Default::default()
        },
    );
    t.feed(BEGIN);
    let b = t.commands()[0].clone();
    for i in (0..count - 1).step_by(1000) {
        let part: String = (i..(i + 1000).min(count - 1)).map(line).collect();
        t.feed(part.as_bytes());
    }
    t.feed(b"needle\r\n");
    (t, b)
}

struct Stages {
    scene: &'static str,
}

impl Stages {
    fn run(
        &self,
        stage: &str,
        f: &mut Filter,
        t: &mut Terminal,
        work: impl FnOnce(&mut Filter, &mut Terminal),
    ) {
        let unpacked = t.history().stats().unpacked;
        paged::READ.set([0; 2]);
        let start = std::time::Instant::now();
        work(f, t);
        let elapsed = start.elapsed().as_secs_f64() * 1000.0;
        let [lines, bytes] = paged::READ.get();
        eprintln!(
            "{} {stage}: {elapsed:.3} ms, {lines} lines, {bytes} bytes, {} blocks unpacked",
            self.scene,
            t.history().stats().unpacked - unpacked
        );
    }
}

fn finish(f: &mut Filter, t: &mut Terminal) {
    while f.scanning() {
        f.step(t);
    }
}

fn scroll_ten_times(lines: i32) -> impl FnOnce(&mut Filter, &mut Terminal) {
    move |f, t| {
        for _ in 0..10 {
            f.scroll_by(lines, ROWS);
            finish(f, t);
            assert_eq!(f.visible_rows(ROWS).count(), ROWS);
        }
    }
}

#[test]
fn narrowing_and_copying_skip_settled_pages_without_matches() {
    let (mut t, b) = log(10_000, japanese);
    let mut f = Filter::new(&mut t, &b, false, 120);
    f.fit(ROWS);
    f.extend_query("need", 120);
    finish_scan(&mut f, &mut t);
    for letter in ["l", "e"] {
        for copy in [false, true] {
            let unpacked = t.history().stats().unpacked;
            paged::READ.set([0; 2]);
            if copy {
                assert_eq!(f.copy_result(&mut t), "needle");
            } else {
                f.extend_query(letter, 120);
                finish_scan(&mut f, &mut t);
                assert_eq!((f.total(), f.matched()), (10_000, 1));
                assert!(f.visible_rows(ROWS).eq(["needle"]));
            }
            assert!(paged::READ.get()[0] <= 40, "{:?}", paged::READ.get());
            assert_eq!(t.history().stats().unpacked, unpacked);
        }
    }
}

#[test]
fn copying_and_narrowing_keep_the_order_during_a_scan_and_after_edits() {
    let (mut t, b) = log(12_000, |i| match i {
        2 => "Needle A\r\n".to_owned(),
        5_000 => "needless B\r\n".to_owned(),
        10_000 => "need C\r\n".to_owned(),
        _ => "other\r\n".to_owned(),
    });
    let mut f = Filter::new(&mut t, &b, false, 120);
    f.fit(ROWS);
    f.extend_query("need", 120);
    for _ in 0..3 {
        f.step(&mut t);
    }
    assert!(f.scanning());
    assert_eq!(
        f.copy_result(&mut t),
        "Needle A\nneedless B\nneed C\nneedle"
    );
    f.extend_query("le", 120);
    assert_eq!(f.copy_result(&mut t), "Needle A\nneedless B\nneedle");
    finish_scan(&mut f, &mut t);
    paged::READ.set([0; 2]);
    assert_eq!(f.copy_result(&mut t), "Needle A\nneedless B\nneedle");
    assert!(paged::READ.get()[0] <= 256 + paged::LINES + 40);
    f.toggle_case(120);
    finish_scan(&mut f, &mut t);
    assert_eq!(f.copy_result(&mut t), "needless B\nneedle");
    f.backspace(120);
    f.backspace(120);
    finish_scan(&mut f, &mut t);
    assert_eq!(f.copy_result(&mut t), "needless B\nneed C\nneedle");
    // 上書きした画面の内容は、次の更新を待たずにコピーに反映する。
    t.feed(b"\x1b[Aneedle D\r\n");
    assert_eq!(f.copy_result(&mut t), "needless B\nneed C\nneedle D");
    f.extend_query("le", 120);
    finish_scan(&mut f, &mut t);
    assert_eq!((f.total(), f.matched()), (12_000, 2));
    assert!(f.visible_rows(ROWS).eq(["needless B", "needle D"]));
    t.feed(b"\x1b[3J");
    assert_eq!(f.copy_result(&mut t), "needle D");
    f.refresh(&mut t, &b, 120);
    finish_scan(&mut f, &mut t);
    assert_eq!(f.matched(), 1);
    assert!(f.visible_rows(ROWS).eq(["needle D"]));
}

#[test]
fn changing_the_lowercase_prefix_or_extending_an_exclusion_can_restore_a_page() {
    let (mut t, b) = log(6_000, |_| "ΑΣΑ\r\n".to_owned());
    let mut f = Filter::new(&mut t, &b, false, 120);
    f.extend_query("ΑΣ", 120);
    finish_scan(&mut f, &mut t);
    assert_eq!(f.matched(), 0);
    f.extend_query("Α", 120);
    finish_scan(&mut f, &mut t);
    assert_eq!(f.matched(), 5_999);
    f.toggle_exclude(120);
    finish_scan(&mut f, &mut t);
    assert_eq!(f.copy_result(&mut t), "needle");
    f.extend_query("Α", 120);
    finish_scan(&mut f, &mut t);
    assert_eq!(f.matched(), 6_000);
    assert_eq!(f.copy_result(&mut t), "ΑΣΑ\n".repeat(5_999) + "needle");
}

#[test]
#[ignore = "large synthetic history"]
fn sparse_search_reports_the_cost_of_narrowing_and_copying() {
    for (scene, line) in [
        ("ascii", ascii as fn(usize) -> String),
        ("japanese", japanese),
    ] {
        let stages = Stages { scene };
        for count in [100_000, 500_000] {
            let (mut t, b) = log(count, line);
            let mut f = Filter::new(&mut t, &b, false, 120);
            f.fit(ROWS);
            for _ in 0..6 {
                if f.query().is_empty() {
                    f.extend_query("needl", 120);
                } else {
                    f.backspace(120);
                }
                finish(&mut f, &mut t);
                stages.run(&format!("{count} narrow"), &mut f, &mut t, |f, t| {
                    f.extend_query("e", 120);
                    finish(f, t);
                });
                assert_eq!((f.total(), f.matched()), (count, 1));
                stages.run(&format!("{count} copy"), &mut f, &mut t, |f, t| {
                    assert_eq!(f.copy_result(t), "needle");
                });
            }
        }
    }
}

#[test]
#[ignore = "large synthetic history"]
fn half_a_million_lines_report_the_cost_of_appending_and_scrolling() {
    for (scene, wide) in [("ascii", false), ("japanese", true)] {
        let line = if wide { japanese } else { ascii };
        let stages = Stages { scene };
        let (mut t, b) = log(500_000, line);
        let mut f = Filter::new(&mut t, &b, false, 120);
        f.fit(ROWS);
        f.extend_query("needle", 120);
        stages.run("first search", &mut f, &mut t, finish);
        assert_eq!((f.total(), f.matched()), (500_000, 1));
        for _ in 0.."needle".len() {
            f.backspace(120);
        }
        stages.run("all rows", &mut f, &mut t, finish);
        assert_eq!(f.matched(), 500_000);

        f.scroll_by(-250_000, ROWS);
        stages.run("jump to the middle", &mut f, &mut t, finish);
        stages.run("scroll the middle", &mut f, &mut t, scroll_ten_times(-3));
        stages.run("scroll back", &mut f, &mut t, scroll_ten_times(3));
        let top = f.visible_rows(1).next().unwrap().to_owned();
        t.feed((0..2_050).map(line).collect::<String>().as_bytes());
        stages.run("append 2,050 lines", &mut f, &mut t, |f, t| {
            f.refresh(t, &b, 120);
            finish(f, t);
        });
        assert_eq!(f.visible_rows(1).next(), Some(top.as_str()));

        f.scroll_by(-i32::MAX, ROWS);
        stages.run("jump to the end", &mut f, &mut t, finish);
        let data: String = (0..2_200).map(|i| emoji(i, wide)).collect();
        assert!(data.len() > paged::BYTES);
        t.feed(data.as_bytes());
        stages.run("append 2,200 lines", &mut f, &mut t, |f, t| {
            f.refresh(t, &b, 120);
            finish(f, t);
        });
        assert_eq!(f.total(), 500_000 + 2_050 + 2_200);
        stages.run("scroll the emoji", &mut f, &mut t, scroll_ten_times(-3));
        f.scroll_by(-i32::MAX, ROWS);
        finish(&mut f, &mut t);
        stages.run("scroll from the end", &mut f, &mut t, scroll_ten_times(3));
        for _ in 0..10 {
            t.feed(line(1).as_bytes());
            f.refresh(&mut t, &b, 120);
            finish(&mut f, &mut t);
        }
        stages.run("append one line, 10 times", &mut f, &mut t, |f, t| {
            for i in 0..10 {
                t.feed(line(i).as_bytes());
                f.refresh(t, &b, 120);
                finish(f, t);
            }
        });
        eprintln!(
            "{scene}: {} bytes retained",
            f.paged().retained_text_bytes()
        );
    }
}

fn unpacking_every_block() -> HistoryConfig {
    HistoryConfig {
        block_bytes: 16_384,
        keep_raw: 0,
        cache_blocks: 0,
        ..Default::default()
    }
}

// 1 画面ずつ動くたびに区間の全体を読むと、読む行数は動いた回数に比例して増える。
#[test]
fn scrolling_a_few_rows_at_a_time_does_not_read_the_page_again() {
    for line in [ascii, japanese] {
        let mut t = Terminal::new(120, 40, unpacking_every_block());
        t.feed(BEGIN);
        let b = t.commands()[0].clone();
        let lines: Vec<_> = (0..10_000).map(line).collect();
        t.feed(lines.concat().as_bytes());
        let mut f = Filter::new(&mut t, &b, false, 120);
        f.fit(ROWS);
        finish_scan(&mut f, &mut t);
        assert!(f.paged().retained_text_bytes() < 16 * 1024);
        f.scroll_by(-5_000, ROWS);
        finish_scan(&mut f, &mut t);

        let unpacked = t.history().stats().unpacked;
        paged::READ.set([0; 2]);
        let mut top = 5_000_i32;
        for step in std::iter::repeat_n(3, 40).chain(std::iter::repeat_n(-3, 40)) {
            f.scroll_by(step, ROWS);
            finish_scan(&mut f, &mut t);
            top -= step;
            let shown = top as usize..top as usize + ROWS;
            assert!(
                f.visible_rows(ROWS)
                    .eq(lines[shown].iter().map(|line| line.trim_end()))
            );
        }
        let [read, _] = paged::READ.get();
        assert!(read <= 2 * paged::LINES, "{read} lines");
        let unpacked = t.history().stats().unpacked - unpacked;
        assert!(unpacked <= 50, "{unpacked} blocks");
        assert!(f.paged().retained_text_bytes() < RETAINED);
        f.hide();
        assert_eq!(f.paged().retained_text_bytes(), 0);
    }
}

// 表示する行のほかに、前後 32 KiB ずつまでを控える。
const RETAINED: usize = 96 * 1024;

#[test]
fn clearing_and_searching_again_does_not_retain_more_text() {
    let mut t = Terminal::new(120, 40, Default::default());
    t.feed(BEGIN);
    let b = t.commands()[0].clone();
    let data: String = (0..5_000).map(japanese).collect();
    let mut f = Filter::new(&mut t, &b, false, 120);
    for round in 0..12 {
        t.feed(data.as_bytes());
        f.refresh(&mut t, &b, 120);
        for query in ["完了", "しました"] {
            f.extend_query(query, 120);
            finish_scan(&mut f, &mut t);
            for lines in [-900, 40, -2_000, 700, -i32::MAX, 500] {
                f.scroll_by(lines, ROWS);
                finish_scan(&mut f, &mut t);
                assert_eq!(f.visible_rows(ROWS).count(), ROWS);
                let retained = f.paged().retained_text_bytes();
                assert!(retained < RETAINED, "{round} {query}: {retained} bytes");
            }
        }
        for _ in 0.."完了しました".chars().count() {
            f.backspace(120);
        }
        t.feed(b"\x1b[3J");
        f.refresh(&mut t, &b, 120);
        finish_scan(&mut f, &mut t);
        assert!(f.total() < 100);
    }
}

// 端に着いてから同じ向きへ動かしても、表示の先頭にある文字を見失わない。
#[test]
fn scrolling_against_the_end_keeps_the_position_for_the_next_width() {
    let mut t = Terminal::new(120, 40, Default::default());
    t.feed(BEGIN);
    t.feed((0..5_000).map(ascii).collect::<String>().as_bytes());
    t.feed(b"\x1b]133;D;0\x07");
    let b = t.commands()[0].clone();
    let mut f = Filter::new(&mut t, &b, false, 120);
    f.fit(ROWS);
    finish_scan(&mut f, &mut t);
    for lines in [-i32::MAX, -3] {
        f.scroll_by(lines, ROWS);
        finish_scan(&mut f, &mut t);
    }
    let head = format!("{:06} ", 5_000 - ROWS);
    for cols in [120, 60, 120] {
        f.reflow(cols, ROWS);
        finish_scan(&mut f, &mut t);
        assert!(f.visible_rows(1).next().unwrap().starts_with(&head));
    }
}

// 控えた行を使っても、毎回読み直したときと同じ行を表示する。
#[test]
fn scrolling_shows_the_same_rows_as_the_output_while_it_changes() {
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = move |below: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % below
    };
    let mixed = |i: usize| match i % 9 {
        0 => "\r\n".to_owned(),
        1 | 2 => ascii(i),
        3 | 4 => japanese(i),
        5 => emoji(i, false),
        6 => emoji(i, true),
        7 => format!("{i} {}\r\n", "e\u{301}か\u{3099}👩‍💻x".repeat(i % 60)),
        _ => format!("{i} short\r\n"),
    };
    for (query, exclude) in [("", false), ("0", false), ("0", true)] {
        let mut t = Terminal::new(
            120,
            20,
            HistoryConfig {
                block_bytes: 4_096,
                ..Default::default()
            },
        );
        t.feed(BEGIN);
        let b = t.commands()[0].clone();
        let mut count = 6_000;
        t.feed((0..count).map(mixed).collect::<String>().as_bytes());
        let mut cols = 120;
        let mut visible = 15;
        let mut f = Filter::new(&mut t, &b, false, cols);
        f.fit(visible);
        f.query.exclude = exclude;
        f.extend_query(query, cols);
        for turn in 0..300 {
            let operation = random(12);
            match operation {
                0..=5 => {
                    let far = [3, 3, 15, 200, 1_500, 9_000][operation as usize];
                    let lines = random(2 * far + 1) as i32 - far as i32;
                    f.scroll_by(lines, visible);
                }
                6 => f.scroll_by([i32::MAX, -i32::MAX][random(2) as usize], visible),
                7 | 8 => {
                    let added = [1, 3, 40, 900][random(4) as usize];
                    let part: String = (count..count + added).map(mixed).collect();
                    t.feed(part.as_bytes());
                    count += added;
                    f.refresh(&mut t, &b, cols);
                }
                9 => {
                    t.feed("\x1b[3A\r\x1b[K書き直した 0 行\x1b[3B\r".as_bytes());
                    f.refresh(&mut t, &b, cols);
                }
                10 => {
                    for _ in 0..random(4) {
                        t.history_mut().discard_oldest_block();
                    }
                    f.refresh(&mut t, &b, cols);
                }
                _ => {
                    cols = [120, 80, 121][random(3) as usize];
                    visible = [15, 9, 30][random(3) as usize];
                    f.reflow(cols, visible);
                }
            }
            if random(3) == 0 {
                // 読み終える前に、次の操作が届く。
                f.step(&mut t);
                continue;
            }
            finish_scan(&mut f, &mut t);
            let text = extract(&mut t, &b, Part::Output);
            let mut matches = f.query.predicate();
            let mut rows = Vec::new();
            for line in text.lines().filter(|line| matches(line)) {
                rows.extend(
                    hayatty_vt::wrap::Wrap::from_text(line, cols as u16)
                        .map(|seg| &line[seg.byte_start as usize..seg.byte_end as usize]),
                );
            }
            assert_eq!(f.row_count(), rows.len(), "{turn} {operation}");
            let top = f.paged().position();
            let shown: Vec<_> = f.visible_rows(visible).collect();
            assert_eq!(shown, rows[top..rows.len().min(top + visible)]);
            assert!(f.paged().retained_text_bytes() < RETAINED);
        }
    }
}
