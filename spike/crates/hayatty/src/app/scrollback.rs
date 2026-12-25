use super::App;

impl App {
    /// Check once per output batch, never for each row. No index or allocation
    /// is needed in the common case where the total is within budget.
    pub(super) fn enforce_scrollback(&mut self) -> bool {
        let mut discarded = false;
        loop {
            let mut total = 0;
            let mut reserve = 0;
            let mut largest = None;
            let mut max = 0;
            for (i, space) in self.spaces.iter().enumerate() {
                for (j, tab) in space.tabs.iter().enumerate() {
                    let history = tab.term.history();
                    let bytes = history.shared_budget_bytes();
                    total += bytes;
                    reserve += history.compression_reserve();
                    if bytes > max && history.line_count() > 0 {
                        largest = Some((i, j));
                        max = bytes;
                    }
                }
            }
            // All terminals share a single cap on outstanding raw bytes.
            total -= reserve.saturating_sub(crate::compression::GLOBAL_LIMIT);
            if total <= self.scrollback.total {
                break;
            }
            let Some((i, j)) = largest else { break };
            let history = self.spaces[i].tabs[j].term.history_mut();
            history.discard_until_freed();
            discarded = true;
        }
        discarded && self.follow_discarded_rows()
    }

    /// Bring the pages and filters up to date once, after every block has gone.
    /// Report whether the front tab now shows different rows.
    fn follow_discarded_rows(&mut self) -> bool {
        let front = (self.current, self.workspace().active);
        let filter_rows = self.filter_rows();
        let (mut moved, mut repaint) = (false, false);
        for (i, space) in self.spaces.iter_mut().enumerate() {
            for (j, tab) in space.tabs.iter_mut().enumerate() {
                let active = (i, j) == front;
                let visible = active && !self.presentation.hidden;
                let history = tab.term.history();
                let (first, empty) = (history.first_pos(), history.line_count() == 0);
                if tab
                    .history_anchor
                    .is_some_and(|anchor| anchor < first || empty)
                {
                    tab.refresh_history(visible);
                    moved |= active;
                    // An open filter covers the page.
                    repaint |= active && tab.filter.is_none();
                }
                if let Some(filter) = &mut tab.filter {
                    filter.pending |= filter.expired(&tab.term);
                    repaint |= visible && tab.refresh_shown_filter(filter_rows);
                }
            }
        }
        if moved {
            self.selection = None;
            self.selecting = false;
            self.pinned = None;
            self.refresh_pinned();
            self.refresh_link();
        }
        self.chrome_dirty |= repaint;
        repaint
    }
}

/// 上限に達した履歴を作る。圧縮の結果が届く時を試験が決めるので、古い行がいつ消えるかも決まる。
#[cfg(test)]
pub(super) mod limited {
    use crate::app::App;
    use hayatty_vt::{
        HistoryConfig, Terminal,
        history::{CompressJob, Compressed, CompressionQueue, Refused},
    };
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
    };

    #[derive(Default)]
    struct State {
        jobs: VecDeque<CompressJob>,
        held: bool,
        busy: bool,
    }

    #[derive(Clone, Default)]
    pub struct Compressor(Arc<Mutex<State>>);

    impl Compressor {
        /// 真の間は、圧縮の結果を渡さない。
        pub fn hold(&self, held: bool) {
            self.0.lock().unwrap().held = held;
        }

        /// 真の間は、出力が止まった履歴のブロックを受け取らない。
        pub fn refuse_idle(&self, busy: bool) {
            self.0.lock().unwrap().busy = busy;
        }
    }

    impl CompressionQueue for Compressor {
        fn submit(&mut self, job: CompressJob) -> Result<(), CompressJob> {
            self.0.lock().unwrap().jobs.push_back(job);
            Ok(())
        }

        fn submit_idle(&mut self, job: CompressJob) -> Result<(), Refused> {
            let mut state = self.0.lock().unwrap();
            if state.busy {
                return Err(Refused::Busy(job));
            }
            state.jobs.push_back(job);
            Ok(())
        }

        fn try_recv(&mut self) -> Option<Compressed> {
            let mut state = self.0.lock().unwrap();
            let job = if state.held {
                None
            } else {
                state.jobs.pop_front()
            };
            job.map(CompressJob::run)
        }
    }

    pub fn terminal(cols: usize, rows: usize) -> (Terminal, Compressor) {
        let config = HistoryConfig {
            budget_bytes: 64 << 10,
            block_bytes: 2048,
            keep_raw: 0,
            ..Default::default()
        };
        let mut term = Terminal::new(cols, rows, config);
        let compressor = Compressor::default();
        term.history_mut()
            .set_compression_queue(Box::new(compressor.clone()), config.budget_bytes / 16);
        (term, compressor)
    }

    /// 番号の付いた、縮みにくい行。
    pub fn lines(numbers: std::ops::Range<u64>) -> String {
        numbers
            .map(|n| format!("{n:06} {:016x}\r\n", n.wrapping_mul(0xabcdef987654321)))
            .collect()
    }

    pub fn first_id(a: &App) -> u64 {
        a.tab().term.history().first_id()
    }
}

/// 出力が止まった後の履歴。
#[cfg(test)]
mod idle_tests {
    use super::limited::{Compressor, lines};
    use crate::{
        app::{
            Action, App, CloseScope, Selection,
            sync_output::HOLD,
            tests::{app, connect_output},
        },
        shell::Output,
    };
    use hayatty_vt::{History, HistoryConfig, Terminal};
    use std::{
        sync::mpsc::Sender,
        time::{Duration, Instant},
    };

    const PROMPT: &str = "\x1b]133;A\x07$ ";

    fn run(output: &str) -> String {
        format!("{PROMPT}\x1b]133;B\x07log\r\n\x1b]133;C\x07{output}\x1b]133;D;0\x07")
    }

    fn connect(a: &mut App) -> (Sender<Output>, Compressor) {
        let config = HistoryConfig {
            block_bytes: 2048,
            ..Default::default()
        };
        let compressor = Compressor::default();
        let tab = a.tab_mut();
        tab.term = Terminal::new(72, 20, config);
        tab.term
            .history_mut()
            .set_compression_queue(Box::new(compressor.clone()), 64 << 10);
        (connect_output(tab), compressor)
    }

    fn history(a: &App) -> &History {
        a.tab().term.history()
    }

    fn raw(a: &App) -> usize {
        history(a).memory().raw_blocks
    }

    /// 出力と、その間に出した圧縮の結果を届ける。起きる予約をしたかを返す。
    fn receive(a: &mut App, tx: &Sender<Output>, bytes: &str) -> bool {
        tx.send(Output::from_bytes(bytes.as_bytes())).unwrap();
        let mut armed = false;
        a.output_event(false, |delay| {
            assert!(delay <= HOLD);
            armed = true;
            true
        });
        notified(a);
        armed
    }

    /// 出力が止まって、予約した時が来た。もう一度起きる予約をしたかを返す。
    fn quiet(a: &mut App) -> bool {
        assert!(a.tab().trim_after.is_some());
        a.tab_mut().trim_after = Some(Instant::now());
        let mut armed = false;
        assert!(!a.output_event(true, |_| {
            armed = true;
            true
        }));
        armed
    }

    /// 圧縮が済んだという通知だけが届いた。
    fn notified(a: &mut App) {
        a.output_event(false, |_| panic!("nothing is left to wait for"));
    }

    #[test]
    fn closed_blocks_are_packed_after_output_stops_and_nothing_wakes_again() {
        for end in ["", PROMPT] {
            let mut a = app();
            let (tx, compressor) = connect(&mut a);
            assert!(receive(&mut a, &tx, &(lines(0..600) + end)));
            assert_eq!(raw(&a), 2);
            // 合図では出すだけで、画面のスレッドでは圧縮しない。
            compressor.hold(true);
            assert!(!quiet(&mut a));
            assert_eq!(raw(&a), 2);
            assert!(history(&a).pending_bytes() > 0 && !history(&a).is_settled());
            assert_eq!(history(&a).stats().compressed_inline, 0);
            // 結果は、出力が無くても取り込む。
            compressor.hold(false);
            notified(&mut a);
            assert!(history(&a).is_settled());
            let memory = history(&a).memory();
            assert_eq!((memory.raw_blocks, history(&a).pending_bytes()), (0, 0));
            assert!(memory.active > 0 && memory.packed - memory.packed_data_bytes < 2048 / 8);
            // もう起きない。小さな出力では、次のブロックが閉じるまで予約もしない。
            assert!(a.tab().trim_after.is_none());
            notified(&mut a);
            assert!(!receive(&mut a, &tx, "\r$ "));
            assert!(a.tab().trim_after.is_none());
        }
    }

    #[test]
    fn output_that_follows_a_prompt_keeps_the_newest_blocks_ready() {
        let mut a = app();
        let (tx, _) = connect(&mut a);
        assert!(receive(&mut a, &tx, &(lines(0..600) + PROMPT)));
        let first = a.tab().trim_after.unwrap();
        for n in 1..6 {
            // 起きる予約は 1 つで、前の予約が済むまで足さない。
            assert!(!receive(
                &mut a,
                &tx,
                &(lines(n * 600..n * 600 + 40) + PROMPT)
            ));
            assert!(a.tab().trim_after.unwrap() > first);
            assert_eq!((raw(&a), history(&a).pending_bytes()), (2, 0));
        }
        // 古い予約で起きても、まだ止まっていなければ出さずに待つ。
        a.tab_mut().trim_after = Some(Instant::now() + Duration::from_secs(60));
        let mut armed = false;
        a.output_event(true, |_| {
            armed = true;
            true
        });
        assert!(armed);
        assert_eq!((raw(&a), history(&a).pending_bytes()), (2, 0));
        // 止まれば圧縮し、また出力が続けば、直近の 2 個を残す決まりに戻る。
        assert!(!quiet(&mut a));
        notified(&mut a);
        assert_eq!(raw(&a), 0);
        for n in 10..14 {
            receive(&mut a, &tx, &lines(n * 600..n * 600 + 300));
        }
        assert_eq!(raw(&a), 2);
    }

    #[test]
    fn a_busy_queue_is_tried_again_and_loses_nothing() {
        let mut a = app();
        let (tx, compressor) = connect(&mut a);
        receive(&mut a, &tx, &(lines(0..600) + PROMPT));
        compressor.refuse_idle(true);
        for _ in 0..3 {
            assert!(quiet(&mut a));
            assert_eq!((raw(&a), history(&a).pending_bytes()), (2, 0));
        }
        compressor.refuse_idle(false);
        assert!(!quiet(&mut a));
        notified(&mut a);
        assert!(history(&a).is_settled());
    }

    #[test]
    fn packing_quiet_tabs_pushes_out_no_history() {
        let mut a = app();
        let (tx, _) = connect(&mut a);
        let used = |a: &App| {
            let tabs = a.spaces.iter().flat_map(|w| &w.tabs);
            tabs.map(|t| t.term.history().shared_budget_bytes())
                .sum::<usize>()
        };
        // 短い履歴でも、上限いっぱいのときに止まって圧縮しただけでは、何も捨てない。
        let mut from = 0;
        for _ in 0..6 {
            receive(&mut a, &tx, &lines(from..from + 90));
            from += 90;
            a.scrollback.total = used(&a);
            assert!(raw(&a) > 0);
            assert!(!quiet(&mut a));
            notified(&mut a);
            assert_eq!(raw(&a), 0);
            assert!(used(&a) <= a.scrollback.total);
            assert_eq!(history(&a).stats().evicted_blocks, 0);
            a.scrollback.total = usize::MAX;
        }
    }

    #[test]
    fn a_picture_that_stays_on_the_screen_is_examined_once() {
        let mut a = app();
        let (tx, _) = connect(&mut a);
        let picture: String = (0..1000)
            .map(|n| format!("\x1b[38;2;1;{};{}m#", n / 256, n % 256))
            .collect();
        assert!(receive(&mut a, &tx, &picture));
        assert!(!quiet(&mut a));
        assert!(a.tab().term.style_count() > 1000);
        // 進み具合の表示などが少し続いても、調べ直す予約をしない。
        for n in 0..40 {
            assert!(!receive(&mut a, &tx, &format!("\r\x1b[32m{n}\x1b[m")));
        }
        // 消えたら、書き足さなくても調べる。
        assert!(receive(&mut a, &tx, "\x1b[2J"));
        assert!(!quiet(&mut a));
        assert!(a.tab().term.style_count() < 10);
    }

    #[test]
    fn unused_memory_is_returned_after_packing_and_after_every_way_to_close() {
        let requests = || crate::compression::tests::REQUESTS.take();
        let mut a = app();
        let (tx, _) = connect(&mut a);
        requests();
        receive(&mut a, &tx, &(lines(0..600) + PROMPT));
        assert_eq!(requests(), 0);
        assert!(!quiet(&mut a));
        notified(&mut a);
        assert_eq!(requests(), 1);
        // ブロックが閉じるまでは、返すものが増えない。
        receive(&mut a, &tx, &(lines(600..610) + PROMPT));
        assert_eq!(requests(), 0);

        // タブ 1 個、ほかのタブ、右のタブ、ワークスペース、ほかのワークスペース。
        for (close, tabs) in [
            ((|a| a.close(0)) as fn(&mut App) -> Action, 1),
            (|a| a.request_close(0, CloseScope::Others(1)), 1),
            (|a| a.request_close(0, CloseScope::Right(0)), 1),
            (|a| a.close_workspace(1), 1),
            (|a| a.request_close(1, CloseScope::OtherWorkspaces), 2),
        ] {
            let mut a = app();
            requests();
            if let Action::ConfirmClose(request) = close(&mut a) {
                assert_eq!(requests(), 0);
                a.apply_close(request);
            }
            assert_eq!(requests(), tabs);
        }
    }

    #[test]
    fn reading_back_finds_the_same_text_after_the_blocks_are_packed() {
        let read = |a: &mut App| {
            // さかのぼって選んだ行。
            a.scroll(false, 60);
            let page: Vec<_> = (0..20)
                .map(|r| a.tab().history.row_text(r).to_owned())
                .collect();
            a.selection = Some(Selection::Drag((0, 0), (12, 20)));
            let copied = a.copy();
            a.selection = None;
            a.scroll(false, i32::MIN / 2);
            // 最後に閉じたブロックの行と、古い行の検索。
            let found = [500, 50].map(|line| {
                a.toggle_history_search();
                a.write(lines(line..line + 1).trim_end());
                assert!((0..1000).any(|_| {
                    a.search_tick(false);
                    a.search_hit().is_some()
                }));
                let found = (a.search_hit(), a.copy());
                a.toggle_history_search();
                found
            });
            a.scroll(false, i32::MIN / 2);
            // コマンドの出力全体と、絞り込んだ出力。
            a.tab_mut().selected = Some(a.tab().term.commands()[0].prompt);
            let output = a.copy();
            a.toggle_filter();
            a.write("abc");
            let filtered = a.copy();
            a.toggle_filter();
            a.tab_mut().selected = None;
            assert!(copied.lines().count() == 13 && !filtered.is_empty());
            (page, copied, found, output, filtered)
        };
        let mut a = app();
        let (tx, _) = connect(&mut a);
        receive(&mut a, &tx, &(run(&lines(0..600)) + PROMPT));
        assert_eq!(raw(&a), 2);
        let before = read(&mut a);
        assert!(!quiet(&mut a));
        notified(&mut a);
        assert_eq!(raw(&a), 0);
        assert!(read(&mut a) == before);
    }
}

/// 終了したコマンドの絞り込みを、履歴の上限と一緒に確かめる。
#[cfg(test)]
mod filter_tests {
    use super::limited::{first_id, lines, terminal};
    use crate::{
        app::{
            App,
            tests::{app, connect_output},
        },
        blocks::Filter,
        shell::Output,
    };
    use hayatty_vt::{CommandBlock, HistoryConfig, Terminal};
    use std::ops::Range;

    const QUERY: &str = "a";

    fn run(name: &str, numbers: Range<u64>) -> String {
        format!(
            "\x1b]133;A\x07$ \x1b]133;B\x07{name}\r\n\x1b]133;C\x07{}",
            lines(numbers)
        )
    }

    /// 前のコマンドの出力の後に 400 行を出して終わったコマンドを絞り込み、次のコマンドを始める。
    /// `after` は、絞り込みを開く前に次のコマンドが出した行の数。
    fn filtered(after: u64) -> (App, CommandBlock) {
        let mut a = app();
        let t = &mut a.tab_mut().term;
        *t = terminal(72, 20).0;
        for output in [run("old", 0..2000), run("log", 2000..2400)] {
            t.feed(output.as_bytes());
            t.feed(b"\x1b]133;D;0\x07");
        }
        let block = t.commands().back().unwrap().clone();
        t.feed(run("next", 5000..5000 + after).as_bytes());
        a.tab_mut().selected = Some(block.prompt);
        a.toggle_filter();
        a.write(QUERY);
        a.scroll(false, -40);
        (a, block)
    }

    fn filter(a: &App) -> &Filter {
        a.spaces[0].tabs[1].filter.as_ref().unwrap()
    }

    fn unpacked(a: &App) -> u64 {
        a.spaces[0].tabs[1].term.history().stats().unpacked
    }

    /// 合計の上限を、いまの使用量より `bytes` だけ小さくする。
    fn shrink(a: &mut App, bytes: usize) -> bool {
        let tabs = a.spaces.iter().flat_map(|w| &w.tabs);
        let used = tabs.map(|t| t.term.history().shared_budget_bytes());
        a.scrollback.total = used.sum::<usize>() - bytes;
        a.enforce_scrollback()
    }

    /// 残っている行を、最初から絞り込んだ結果と比べる。
    fn assert_like_new(a: &mut App, block: &CommandBlock) {
        let tab = &mut a.spaces[0].tabs[1];
        let cols = tab.term.cols();
        let mut new = Filter::new(&mut tab.term, block, false, cols);
        new.query = QUERY.into();
        new.apply(cols);
        let f = tab.filter.as_ref().unwrap();
        assert_eq!((f.total, f.matched()), (new.total, new.matched()));
        assert_eq!(f.row_count(), new.row_count());
        assert_eq!(f.result(), new.result());
    }

    #[test]
    fn a_finished_filter_changes_only_when_its_own_lines_leave() {
        // 出力の末尾が画面に残っているうちに開く場合と、全部が履歴に移ってから開く場合。
        for after in [5, 100] {
            // 全タブの合計の上限と、1 タブの上限。まとまった出力では、取り込む途中でも行が消える。
            for output in [0, 30, 150] {
                let shared = output == 0;
                let (mut a, block) = filtered(after);
                let tx = connect_output(a.tab_mut());
                tx.send(Output::from_bytes(b"\r")).unwrap();
                a.handle_wake();
                let mut sent = 6000;
                let (mut before, mut partial) = (0, 0);
                let rows = a.filter_rows();
                loop {
                    let first = first_id(&a);
                    let (key, count) = (filter(&a).visible_key(rows), unpacked(&a));
                    let repaint = if shared {
                        shrink(&mut a, 1)
                    } else {
                        tx.send(Output::from_bytes(lines(sent..sent + output).as_bytes()))
                            .unwrap();
                        sent += output;
                        a.handle_wake()
                    };
                    if filter(&a).total == 0 || shared && first_id(&a) == first {
                        break;
                    }
                    let context = format!("after {after}, output {output}, first {first}");
                    let changed = filter(&a).visible_key(rows) != key;
                    assert_eq!(repaint, changed, "{context}");
                    assert!(!filter(&a).pending, "{context}");
                    if first_id(&a) <= block.output.line {
                        assert!(!changed, "{context}");
                        assert_eq!(unpacked(&a), count, "{context}");
                        before += usize::from(first_id(&a) > first);
                    } else {
                        assert_eq!(changed, first_id(&a) > first, "{context}");
                        // 画面に残っていた末尾だけは、履歴に移った後に 1 回読む。
                        let tail = if after == 5 && partial == 0 { 3 } else { 0 };
                        assert!(unpacked(&a) - count <= tail, "{context}");
                        partial += usize::from(changed);
                        assert_like_new(&mut a, &block);
                    }
                }
                assert!(before >= 2 && partial >= 2, "{before} {partial}");
                assert_like_new(&mut a, &block);
            }
        }
    }

    #[test]
    fn a_background_filter_waits_for_its_own_lines_to_leave() {
        let (mut a, block) = filtered(100);
        a.select_tab(0);
        let mut before = 0;
        while a.spaces[0].tabs[1].term.history().first_id() <= block.output.line {
            assert!(!filter(&a).pending);
            assert!(!shrink(&mut a, 1));
            before += 1;
        }
        assert!(before >= 3);
        assert!(filter(&a).pending);
        let (total, count) = (filter(&a).total, unpacked(&a));
        a.spaces[0].tabs[1].refresh_filter();
        assert!(!filter(&a).pending && filter(&a).total < total);
        assert_eq!(unpacked(&a), count);
        assert_like_new(&mut a, &block);
    }

    #[test]
    fn erasing_the_history_empties_a_finished_filter_at_once() {
        let (mut a, _) = filtered(100);
        let tx = connect_output(a.tab_mut());
        tx.send(Output::from_bytes(b"\x1b[3J")).unwrap();
        assert!(a.handle_wake());
        assert_eq!((filter(&a).total, a.copy().as_str()), (0, ""));
        tx.send(Output::from_bytes(b"next\r\n")).unwrap();
        assert!(!a.handle_wake());
    }

    #[test]
    fn a_filter_behind_the_alternate_screen_catches_up_on_return() {
        let (mut a, block) = filtered(100);
        let tx = connect_output(a.tab_mut());
        tx.send(Output::from_bytes(b"\x1b[?1049h")).unwrap();
        a.handle_wake();
        let result = filter(&a).result();
        while first_id(&a) <= block.output.line {
            assert!(!shrink(&mut a, 1));
        }
        assert!(filter(&a).pending);
        assert_eq!(filter(&a).result(), result);
        a.scrollback.total = usize::MAX;
        tx.send(Output::from_bytes(b"\x1b[?1049l")).unwrap();
        assert!(a.handle_wake());
        assert!(!filter(&a).pending);
        assert_ne!(filter(&a).result(), result);
        assert_like_new(&mut a, &block);
    }

    #[test]
    fn several_evictions_refresh_the_page_and_the_filter_once() {
        let config = HistoryConfig {
            block_bytes: 2048,
            keep_raw: 0,
            cache_blocks: 0,
            ..Default::default()
        };
        for filtering in [false, true] {
            let mut a = app();
            let t = &mut a.tab_mut().term;
            *t = Terminal::new(72, 20, config);
            t.feed(run("log", 0..2000).as_bytes());
            // ブロックを閉じた直後は、最後の履歴行を読むのにも展開が要る。
            let sealed = t.history().stats().sealed_blocks;
            let mut sent = 2000;
            while t.history().stats().sealed_blocks == sealed {
                t.feed(lines(sent..sent + 1).as_bytes());
                sent += 1;
            }
            if filtering {
                a.toggle_filter();
            } else {
                a.scroll(false, i32::MAX);
            }
            let once = |a: &mut App, bytes: usize| {
                let before = *a.tab().term.history().stats();
                assert!(shrink(a, bytes));
                let after = a.tab().term.history().stats();
                (
                    after.evicted_blocks - before.evicted_blocks,
                    after.unpacked - before.unpacked,
                )
            };
            // 圧縮したブロックは塊を分け合うので、確保量が減るまでに何個か消えることがある。
            let (few, reads) = once(&mut a, 1);
            assert!((1..4).contains(&few) && reads > 0, "{few} {reads}");
            let (blocks, several) = once(&mut a, 10_000);
            assert!(blocks >= 5 && blocks > few, "{blocks} {few}");
            assert!(several <= reads + 1, "{several} {reads}");
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::app::{
        App, PAD, Selection, TOP, TextPos,
        tests::{app, connect_output, grid},
    };
    use crate::blocks::{Part, extract};
    use crate::{preferences::scrollback, shell::Output};
    use hayatty_vt::{HistoryConfig, Terminal};
    use std::sync::mpsc::Sender;

    /// 先頭が履歴へ移った 1 行を出したコマンドと、その下で実行しているコマンド。`one` のある行と、
    /// 画面に残っている長い行の文字も返す。
    fn long_line_above_a_running_command() -> (App, Sender<Output>, usize, String) {
        let mut a = app();
        grid(&mut a, 40, 10);
        let tx = connect_output(a.tab_mut());
        let start = |name: &str| format!("\x1b]133;A\x07$ \x1b]133;B\x07{name}\r\n\x1b]133;C\x07");
        let line = "x".repeat(299) + " needle " + &"x".repeat(98);
        let long = start("long") + &line + "\r\n\x1b]133;D;0\x07";
        let output = long + &start("tail") + "one\r\n";
        tx.send(Output::from_bytes(output.as_bytes())).unwrap();
        a.handle_wake();
        let term = &a.tab().term;
        let row = (0..10).find(|&row| term.row_text(row) == "one").unwrap();
        let (kept, below) = (term.text_pos_of(0, 0), term.text_pos_of(row, 0));
        assert!((40..300).contains(&kept.cell) && kept.line < below.line);
        (a, tx, row, line[kept.cell as usize..].to_owned())
    }

    /// 履歴だけを消す。`limit` なら、全部のタブの合計を上限に収める処理で捨てさせる。
    fn erase(a: &mut App, tx: &Sender<Output>, limit: bool) {
        if limit {
            a.scrollback.total = 0;
            a.enforce_scrollback();
            a.clear_expired_drag();
            a.scrollback.total = usize::MAX;
        } else {
            tx.send(Output::from_bytes(b"\x1b[3J")).unwrap();
            a.handle_wake();
        }
        assert_eq!(a.tab().term.history().line_count(), 0);
    }

    #[test]
    fn what_points_to_the_screen_stays_when_the_start_of_a_line_is_erased() {
        for limit in [false, true] {
            let (mut a, tx, row, left) = long_line_above_a_running_command();
            let running = a.tab().term.commands().back().unwrap().prompt;
            a.tab_mut().selected = Some(running);
            // 長い行の残りと、その下の行。
            for (row, text) in [(0, &left[1..4]), (row, "one")] {
                let start = a.tab().term.text_pos_of(row, usize::from(row == 0));
                let end = TextPos {
                    cell: start.cell + 3,
                    ..start
                };
                a.selection = Some(Selection::Anchored {
                    anchor: end,
                    end: start,
                    pointer: (0, 0),
                });
                erase(&mut a, &tx, limit);
                assert_eq!(a.text_range(), Some((start, end)), "{limit}");
                assert_eq!(a.copy(), text, "{limit}");
            }
            assert_eq!(a.block().unwrap().prompt, running);
            let term = &mut a.tab_mut().term;
            let blocks: Vec<_> = term.commands().iter().cloned().collect();
            let mut copy = |b, part| extract(term, b, part);
            assert_eq!(copy(&blocks[0], Part::Command), "");
            assert_eq!(copy(&blocks[0], Part::Output), left);
            assert_eq!(copy(&blocks[1], Part::Both), "tail\none");
            // 実行中のコマンドの絞り込みは、この後の出力も追う。
            a.selection = None;
            a.toggle_filter();
            tx.send(Output::from_bytes(b"\x1b[3Jtwo\r\n")).unwrap();
            a.handle_wake();
            assert_eq!(a.tab().filter.as_ref().unwrap().result(), "one\ntwo");

            // 検索の結果は、出力が届かなくても同じ文字を指す。
            let (mut a, tx, ..) = long_line_above_a_running_command();
            a.toggle_history_search();
            a.write("needle");
            while a.search_tick(false) {}
            assert_eq!(a.copy(), "needle");
            erase(&mut a, &tx, limit);
            assert_eq!(a.copy(), "needle", "{limit}");

            // 残った文字をダブルクリックすると、その語だけを選ぶ。
            a.toggle_history_search();
            let at = 300 - a.tab().term.text_pos_of(0, 0).cell as i32;
            let (w, h) = (a.font.cell_width(), a.font.line_height());
            let (x, y) = (a.left() + PAD + at % 40 * w, TOP + at / 40 * h);
            a.local_click(x + w / 2, y + h / 2, 2, Default::default());
            assert_eq!(a.copy(), "needle", "{limit}");
        }
    }

    #[test]
    fn what_points_to_the_erased_start_of_a_line_is_dropped() {
        for limit in [false, true] {
            // 消えた文字から選んでいたら、残りだけを写さずに取り消す。
            let (mut a, tx, row, left) = long_line_above_a_running_command();
            let kept = a.tab().term.text_pos_of(0, 0);
            a.selection = Some(Selection::Anchored {
                anchor: a.tab().term.text_pos_of(row, 1),
                end: TextPos {
                    cell: kept.cell - 1,
                    ..kept
                },
                pointer: (0, 0),
            });
            erase(&mut a, &tx, limit);
            assert!(a.selection.is_none(), "{limit}");
            // 終わったコマンドの絞り込みからも、消えた文字を除く。
            let (mut a, tx, ..) = long_line_above_a_running_command();
            a.tab_mut().selected = a.tab().term.commands().front().map(|b| b.prompt);
            a.toggle_filter();
            let filtered = |a: &App| a.tab().filter.as_ref().unwrap().result();
            assert_eq!(filtered(&a).len(), 405);
            erase(&mut a, &tx, limit);
            assert_eq!(filtered(&a), left, "{limit}");
        }
        // 画面を占めていた出力が短くなったら、見出しに固定しない。
        let (mut a, tx, ..) = long_line_above_a_running_command();
        let output = "x".repeat(405) + "\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07";
        tx.send(Output::from_bytes(output.as_bytes())).unwrap();
        a.handle_wake();
        assert_eq!(a.pinned_name(), Some("tail"));
        erase(&mut a, &tx, false);
        assert_eq!(a.pinned_name(), None);
        // 続けて届いた出力で新しい履歴ができても、消えた文字は表示に残らない。
        let (mut a, tx, ..) = long_line_above_a_running_command();
        a.scroll(false, 3);
        assert_eq!(a.tab().history.rows.len(), 3);
        let output = "\x1b[3J".to_owned() + &"next\r\n".repeat(12);
        tx.send(Output::from_bytes(output.as_bytes())).unwrap();
        assert!(a.handle_wake());
        let tab = a.tab();
        let top = &tab.history.rows[0];
        let first = tab.term.history().first_pos();
        assert!(first.cell > 0);
        assert_eq!((top.line, top.cell_start), (first.line, first.cell));
        // 途中から始まる行を読んでいるときに幅を変えても、同じ文字が先頭の行にある。
        a.scroll(false, -2);
        let anchor = a.tab().history_anchor.unwrap();
        assert!(anchor.line == first.line && anchor.cell > first.cell);
        grid(&mut a, 30, 10);
        let top = &a.tab().history.rows[0];
        let cells = top.cell_start..top.cell_start + u32::from(top.cells);
        assert!(top.line == anchor.line && cells.contains(&anchor.cell));
    }

    #[test]
    fn reads_mib_limits_and_rejects_invalid_or_overflowing_sizes() {
        let parse = |text: &str| scrollback(&text.parse().unwrap());
        let defaults = parse("");
        assert_eq!(defaults.per_terminal, 16 << 20);
        assert_eq!(defaults.total, 256 << 20);
        let changed = parse("[scrollback]\nlimit-per-terminal='8MiB'\nlimit-total='64MiB'");
        assert_eq!(changed.per_terminal, 8 << 20);
        assert_eq!(changed.total, 64 << 20);
        let invalid =
            parse("[scrollback]\nlimit-per-terminal='0MiB'\nlimit-total='18446744073709551615MiB'");
        assert_eq!(invalid.per_terminal, defaults.per_terminal);
        assert_eq!(invalid.total, defaults.total);
    }

    #[test]
    fn shared_limit_covers_background_tabs_and_other_workspaces() {
        let mut a = app();
        a.scrollback.total = 2 << 20;
        let senders: Vec<_> = a
            .spaces
            .iter_mut()
            .flat_map(|w| &mut w.tabs)
            .map(connect_output)
            .collect();
        let mut state = 12345_u32;
        let mut bytes = Vec::new();
        for _ in 0..800 {
            for _ in 0..65 {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                bytes.push(32 + ((state >> 24) % 95) as u8);
            }
            bytes.extend_from_slice(b"\r\n");
        }
        for _ in 0..24 {
            for sender in &senders {
                sender.send(Output::from_bytes(&bytes)).unwrap();
            }
            a.sync_output();
            let bytes: usize = a
                .spaces
                .iter()
                .flat_map(|w| &w.tabs)
                .map(|t| t.term.history().total_bytes())
                .sum();
            assert!(bytes <= a.scrollback.total);
        }
        for tab in a.spaces.iter().flat_map(|w| &w.tabs) {
            let history = tab.term.history();
            assert!(history.first_id() > 0 && history.line_count() > 0);
        }
    }

    #[test]
    fn idle_timer_releases_unused_capacity_once_without_a_prompt() {
        let mut a = app();
        let tx = connect_output(a.tab_mut());
        tx.send(Output::from_bytes(&b"output\r\n".repeat(6000)))
            .unwrap();
        a.output_event(false, |_| true);
        let before = a.tab().term.history().total_bytes();
        assert!(a.tab().trim_after.is_some());
        a.tab_mut().trim_after = Some(std::time::Instant::now());
        assert!(!a.output_event(true, |_| panic!("idle timer repeated")));
        assert!(a.tab().term.history().total_bytes() < before);
        assert!(a.tab().trim_after.is_none());
    }

    #[test]
    fn the_screen_returns_its_spare_memory_at_a_prompt_or_when_output_stops() {
        for (last, prompt) in [("\x1b]133;A\x07$ ", true), ("done", false)] {
            let mut a = app();
            let tx = connect_output(a.tab_mut());
            let fresh = a.tab().term.screen_allocated_bytes();
            tx.send(Output::from_bytes(b"\x1b[?1049h\x1b[Hpager"))
                .unwrap();
            a.output_event(false, |_| true);
            assert!(a.tab().trim_after.is_none());
            tx.send(Output::from_bytes(format!("\x1b[?1049l{last}").as_bytes()))
                .unwrap();
            a.output_event(false, |_| true);
            assert_eq!(a.tab().trim_after.is_none(), prompt);
            if !prompt {
                assert!(a.tab().term.screen_allocated_bytes() > fresh);
                a.tab_mut().trim_after = Some(std::time::Instant::now());
                a.output_event(true, |_| panic!("idle timer repeated"));
            }
            assert_eq!(a.tab().term.screen_allocated_bytes(), fresh);
        }
    }

    #[test]
    fn a_background_filter_prunes_shared_evictions_when_selected() {
        let mut a = app();
        let t = &mut a.tab_mut().term;
        *t = Terminal::new(
            32,
            4,
            HistoryConfig {
                block_bytes: 512,
                ..Default::default()
            },
        );
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07log\r\n\x1b]133;C\x07");
        t.feed(&b"long-running command\r\n".repeat(1200));
        let command = t.commands()[0].clone();
        a.toggle_filter();
        let initial = a.tab().filter.as_ref().unwrap().total;
        a.select_tab(0);
        a.scrollback.total = a
            .spaces
            .iter()
            .flat_map(|w| &w.tabs)
            .map(|t| t.term.history().shared_budget_bytes())
            .sum::<usize>()
            - 1;
        assert!(!a.enforce_scrollback());
        assert!(a.spaces[0].tabs[1].filter.as_ref().unwrap().pending);
        a.select_tab(1);
        let tab = a.tab_mut();
        let f = tab.filter.as_ref().unwrap();
        assert!(!f.pending);
        assert!(f.total < initial);
        assert_eq!(
            f.result(),
            crate::blocks::extract(&mut tab.term, &command, crate::blocks::Part::Output)
        );
    }

    #[test]
    fn largest_history_loses_oldest_block_and_reanchors_the_view() {
        let mut a = app();
        let t = &mut a.tab_mut().term;
        *t = Terminal::new(
            32,
            4,
            HistoryConfig {
                block_bytes: 512,
                ..Default::default()
            },
        );
        t.feed(&b"long-running command\r\n".repeat(1200));
        a.spaces[1].tabs[0].term.feed(&b"keep\r\n".repeat(25));
        a.scroll(false, 2000);
        let before = a.tab().term.history().first_id();
        a.scrollback.total = a
            .spaces
            .iter()
            .flat_map(|w| &w.tabs)
            .map(|t| t.term.history().shared_budget_bytes())
            .sum::<usize>()
            - 1;
        assert!(a.enforce_scrollback());
        let first = a.tab().term.history().first_id();
        assert!(first > before);
        assert_eq!(a.tab().history.rows[0].line, first);
        assert_eq!(a.spaces[1].tabs[0].term.history().first_id(), 0);
    }
}

#[cfg(test)]
mod deferred_tests {
    use super::App;
    use crate::app::{
        Selection,
        tests::{app, connect_output},
    };
    use crate::shell::Output;
    use hayatty_vt::{HistoryConfig, Terminal};

    fn read_page(a: &mut App) -> (String, String) {
        let first = a.tab().history.row_text(0).to_owned();
        a.selection = Some(Selection::Drag((0, 0), (2, 6)));
        (first, a.copy())
    }

    #[test]
    fn ten_hidden_evictions_restore_the_same_styled_page_once() {
        let run = |background: bool| {
            let mut a = app();
            let t = &mut a.tab_mut().term;
            *t = Terminal::new(
                80,
                40,
                HistoryConfig {
                    block_bytes: 2048,
                    keep_raw: 0,
                    ..Default::default()
                },
            );
            for n in 0..4500 {
                t.feed(format!("\x1b[1;31mrow {n:04} 日本語\x1b[0m\r\n").as_bytes());
            }
            a.scroll(false, i32::MAX);
            if background {
                a.select_tab(0);
            }
            let before = a.spaces[0].tabs[1].term.history().stats().unpacked;
            for _ in 0..10 {
                let first = a.spaces[0].tabs[1].term.history().first_id();
                a.scrollback.total = a
                    .spaces
                    .iter()
                    .flat_map(|w| &w.tabs)
                    .map(|t| t.term.history().shared_budget_bytes())
                    .sum::<usize>()
                    - 1;
                assert_eq!(a.enforce_scrollback(), !background);
                let tab = &a.spaces[0].tabs[1];
                let h = tab.term.history();
                assert!(h.first_id() > first && h.line_count() >= 40);
                assert_eq!(tab.history_anchor.unwrap().line, h.first_id());
                if background {
                    assert_eq!(tab.history.text.capacity(), 0);
                    assert_eq!(tab.history.rows.capacity(), 0);
                    assert_eq!(h.stats().unpacked, before);
                }
            }
            if background {
                a.select_tab(1);
            }
            let tab = a.tab();
            assert_eq!(tab.history.rows.len(), 40);
            assert_eq!(tab.history.rows[0].line, tab.term.history().first_id());
            let style = tab.history.row_spans(0)[0].style;
            let unpacked = tab.term.history().stats().unpacked;
            a.select_tab(1);
            assert_eq!(a.tab().term.history().stats().unpacked, unpacked);
            (read_page(&mut a), style)
        };
        let reference = run(false);
        assert!(reference.0.1.contains("日本語"));
        assert_eq!(run(true), reference);
    }

    #[test]
    fn hidden_partial_page_tracks_output_resize_clear_and_alternate_screen() {
        let mut a = app();
        let tab = a.tab_mut();
        tab.term = Terminal::new(8, 3, Default::default());
        let tx = connect_output(tab);
        tab.term
            .feed(b"0123456789abcdefghijklmnopqrst\r\n1\r\n2\r\n3\r\n4\r\n5");
        a.scroll(false, 5);
        let anchor = a.tab().history_anchor.unwrap();
        assert!(anchor.cell > 0);
        a.select_tab(0);
        for width in [13, 9, 8] {
            let (w, h) = a
                .grid_window_size(width, 3, (0, 0), (i32::MAX, i32::MAX))
                .unwrap();
            a.resize(w, h);
            let tab = &a.spaces[0].tabs[1];
            assert_eq!(tab.history_anchor, Some(anchor));
            assert!(tab.history.rows.is_empty());
        }
        a.select_tab(1);
        assert_eq!(a.tab().history.rows[0].cell_start, anchor.cell);
        a.scroll(false, -4);
        assert_eq!(a.tab().history.rows.len(), 1);
        a.select_tab(0);
        let send = |a: &mut App, bytes: &[u8]| {
            tx.send(Output::from_bytes(bytes)).unwrap();
            a.sync_output();
        };
        send(&mut a, b"\r\n6\r\n7");
        assert!(a.spaces[0].tabs[1].history.rows.is_empty());
        a.select_tab(1);
        assert_eq!(a.tab().history.rows.len(), 3);
        assert_eq!(a.tab().history.row_text(2), "4");
        for clear in [b"\x1b[3J".as_slice(), b"\x1b[?1049h"] {
            a.tab_mut().latest();
            a.scroll(false, 1);
            assert_eq!(a.tab().history.rows.len(), 1);
            a.select_tab(0);
            send(&mut a, b"\r\n8\r\n9");
            assert!(a.spaces[0].tabs[1].history_anchor.is_some());
            send(&mut a, clear);
            send(&mut a, b"\x1b[?1049l\r\n10\r\n11\r\n12");
            a.select_tab(1);
            assert!(a.tab().history_anchor.is_none());
            assert!(a.tab().history.rows.is_empty());
        }
    }

    #[test]
    fn per_tab_limit_discards_history_without_decoding_it_in_the_background() {
        let mut a = app();
        let tab = a.tab_mut();
        tab.term = Terminal::new(
            80,
            40,
            HistoryConfig {
                budget_bytes: 64 << 10,
                block_bytes: 2048,
                keep_raw: 0,
                ..Default::default()
            },
        );
        let tx = connect_output(tab);
        let lines = |start: usize, count: usize| {
            (start..start + count)
                .map(|n| {
                    format!(
                        "{n:06} {:016x}\r\n",
                        (n as u64).wrapping_mul(0xabcdef987654321)
                    )
                })
                .collect::<String>()
        };
        tab.term.feed(lines(0, 3000).as_bytes());
        a.scroll(false, i32::MAX);
        let before = a.tab().term.history().stats().to_owned();
        assert!(before.evicted_blocks > 0);
        a.select_tab(0);
        for i in 0..10 {
            tx.send(Output::from_bytes(lines(3000 + i * 180, 180).as_bytes()))
                .unwrap();
            a.sync_output();
            let tab = &a.spaces[0].tabs[1];
            assert_eq!(
                tab.history_anchor.unwrap().line,
                tab.term.history().first_id()
            );
            assert!(tab.history.rows.is_empty());
            assert_eq!(tab.term.history().stats().unpacked, before.unpacked);
        }
        a.select_tab(1);
        let tab = a.tab();
        let h = tab.term.history();
        assert!(h.stats().compressed_blocks > before.compressed_blocks);
        assert_eq!(tab.history.rows.len(), 40);
        assert_eq!(tab.history.rows[0].line, h.first_id());
        assert!(
            tab.history
                .row_text(0)
                .starts_with(&format!("{:06} ", h.first_id()))
        );
    }

    #[test]
    fn hidden_window_restores_history_for_copy_or_presentation() {
        for copy_first in [false, true] {
            let mut a = app();
            let tab = a.tab_mut();
            let tx = connect_output(tab);
            tab.term = Terminal::new(12, 3, Default::default());
            tab.term.feed(b"one\r\ntwo\r\nthree\r\nfour");
            a.scroll(false, 1);
            a.change_visibility(false);
            tx.send(Output::from_bytes(b"\r\nfive\r\nsix")).unwrap();
            a.sync_output();
            assert!(a.tab().history.rows.is_empty());
            if copy_first {
                a.selection = Some(Selection::Drag((0, 0), (2, 5)));
                assert_eq!(a.copy(), "one\ntwo\nthree");
                assert_eq!(a.tab().history.rows.len(), 3);
            }
            a.change_visibility(true);
            assert_eq!(a.tab().history.row_text(0), "one");
            assert_eq!(a.tab().history.row_text(2), "three");
        }
    }
}
