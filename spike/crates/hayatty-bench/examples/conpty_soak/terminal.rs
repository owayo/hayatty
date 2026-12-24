//! 端末 1 つの始まりから終わりまで。

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use hayatty_pty::{
    Backend, ClosePath, EnvPlan, ReaderEvent, Session, SessionOptions, command_line,
    open_process_for_query, wait_process,
};
use hayatty_vt::{HistoryConfig, Terminal};

use crate::stream::{Checker, Lines, mix};
use crate::usage::Latency;
use crate::writer;

const SIZES: [(u16, u16); 5] = [(80, 24), (100, 30), (120, 40), (132, 43), (160, 50)];
/// 書き手に頼む終了コード。
const EXIT_CODE: u8 = 7;

/// 全部の端末の合計。
#[derive(Default)]
pub struct Totals {
    pub bytes: AtomicU64,
    pub lines: AtomicU64,
    pub opened: AtomicU64,
    /// 入力が一度も処理されなかった端末と、同梱版で始まりの問い合わせが届かなかった端末の数。
    pub deaf: AtomicU64,
    pub ungreeted: AtomicU64,
    /// 書き手が終わるまで読んだ端末と、動いている途中で閉じた端末の数。
    pub exited: AtomicU64,
    pub closed: AtomicU64,
    pub resizes: AtomicU64,
    /// 端末を作ってから、最初の入力に応答が返るまでの時間。
    pub starting: Mutex<Latency>,
    /// 2 回目からの往復の時間。
    pub round_trips: Mutex<Latency>,
    /// 途中で閉じる処理が戻るまでの時間。
    pub closing: Mutex<Latency>,
    pub failures: Mutex<Vec<String>>,
    pub stopping: AtomicBool,
}

/// いまの処理と、始めた時刻。戻ってこない処理を、別のスレッドから見つける。終わった後は空になる。
pub struct Beat(Mutex<Option<(Instant, &'static str)>>);

impl Beat {
    pub fn new() -> Self {
        Beat(Mutex::new(Some((Instant::now(), "始める処理"))))
    }

    pub fn enter(&self, what: &'static str) {
        *self.0.lock().unwrap() = Some((Instant::now(), what));
    }

    pub fn finish(&self) {
        *self.0.lock().unwrap() = None;
    }

    pub fn finished(&self) -> bool {
        self.0.lock().unwrap().is_none()
    }

    /// `limit` を超えて戻らない処理の名前。
    pub fn stuck(&self, limit: Duration) -> Option<&'static str> {
        let (since, what) = (*self.0.lock().unwrap())?;
        (since.elapsed() > limit).then_some(what)
    }
}

pub struct Plan<'a> {
    pub backend: &'a Backend,
    pub exe: &'a str,
    pub seed: u64,
    /// 1 秒あたりに書くバイト数と、始めに速さを絞らずに書くバイト数。
    pub rate: u64,
    pub burst: u64,
    pub fault: &'a str,
    /// 端末を終える時刻。無ければ、全体が終わるまで動かす。
    pub until: Option<Instant>,
    /// 書き手の終了を待たずに閉じる。タブを閉じる操作にあたる。
    pub close: bool,
    /// 往復と大きさの変更の、間隔の目安。
    pub ping: Duration,
    pub resize: Duration,
    /// 新しい行と応答を待つ上限。
    pub limit: Duration,
}

struct Random {
    seed: u64,
    step: u64,
}

impl Random {
    fn below(&mut self, end: u64) -> u64 {
        self.step += 1;
        mix(self.seed, self.step) % end
    }

    fn size(&mut self) -> (u16, u16) {
        SIZES[self.below(SIZES.len() as u64) as usize]
    }

    /// `around` の 0.5〜1.5 倍。
    fn about(&mut self, around: Duration) -> Duration {
        around.mul_f64(0.5 + self.below(100) as f64 / 100.0)
    }
}

/// 届いた出力の受け取り側。本体と同じ端末コアが問い合わせに答える。
struct Receiver<'a> {
    term: Terminal,
    checker: Checker,
    totals: &'a Totals,
    /// 応答を待っている往復の番号と、送った時刻。
    waiting: Option<(u64, Instant)>,
    /// 往復が 1 回でも済んだか。
    answered: bool,
    last_line: Instant,
}

impl Receiver<'_> {
    fn feed(
        &mut self,
        bytes: &[u8],
        mut send: impl FnMut(&[u8]) -> Result<(), String>,
    ) -> Result<(), String> {
        self.totals.bytes.fetch_add(bytes.len() as u64, Relaxed);
        let mut sent = Ok(());
        self.term.feed_with_replies(bytes, |reply| {
            if sent.is_ok() {
                sent = send(&reply);
            }
        });
        sent?;
        let before = self.checker.next;
        let totals = self.totals;
        self.checker.feed(bytes, |id| {
            if let Some((_, at)) = self.waiting.take_if(|(waited, _)| *waited == id) {
                self.answered = true;
                let times = if id == 1 {
                    &totals.starting
                } else {
                    &totals.round_trips
                };
                times.lock().unwrap().record(at.elapsed());
            }
        })?;
        if self.checker.next != before {
            self.last_line = Instant::now();
            totals.lines.fetch_add(self.checker.next - before, Relaxed);
        }
        Ok(())
    }
}

/// 端末を始め、出力を照合しながら入力と大きさの変更を続けて、終える。異常があれば、その説明を返す。
pub fn run(plan: &Plan<'_>, totals: &Totals, beat: &Beat) -> Result<(), String> {
    let mut random = Random {
        seed: plan.seed ^ 0x5011,
        step: 0,
    };
    let (cols, rows) = random.size();
    let command = command_line(&[
        plan.exe,
        writer::ARG,
        plan.backend.name(),
        &plan.seed.to_string(),
        &plan.rate.to_string(),
        &plan.burst.to_string(),
        plan.fault,
    ]);
    let env = EnvPlan::product();
    let mut options = SessionOptions::new(plan.backend, &command, &env);
    (options.cols, options.rows) = (cols, rows);
    beat.enter("作成");
    let begun = Instant::now();
    let session = Session::start(&options).map_err(|e| format!("始められない: {e}"))?;
    totals.opened.fetch_add(1, Relaxed);
    let inbox = matches!(plan.backend, Backend::Inbox);
    let lines = Lines {
        seed: plan.seed,
        inbox,
    };
    let mut receiver = Receiver {
        term: Terminal::new(cols.into(), rows.into(), HistoryConfig::disabled()),
        checker: Checker::new(lines),
        totals,
        waiting: None,
        answered: false,
        last_line: Instant::now(),
    };
    let result = drive(plan, session, &mut receiver, &mut random, begun, beat);
    if !receiver.answered {
        totals.deaf.fetch_add(1, Relaxed);
    }
    if !inbox && !receiver.checker.greeted {
        totals.ungreeted.fetch_add(1, Relaxed);
        let also = result.err().unwrap_or_default();
        return Err(format!("始まりの問い合わせが届かない。{also}"));
    }
    result
}

fn drive(
    plan: &Plan<'_>,
    session: Session,
    receiver: &mut Receiver<'_>,
    random: &mut Random,
    begun: Instant,
    beat: &Beat,
) -> Result<(), String> {
    let totals = receiver.totals;
    let send = |bytes: &[u8]| {
        beat.enter("入力");
        let sent = session.write(bytes);
        beat.enter("受信");
        sent.map_err(|e| format!("入力を書けない: {e}"))
    };
    let (mut pings, mut quitting) = (0u64, false);
    let mut next_ping = Instant::now();
    let mut next_resize = next_ping + plan.resize;
    let exited = loop {
        let now = Instant::now();
        if let Some((id, at)) = receiver.waiting
            && now - at > plan.limit
        {
            return Err(if receiver.answered {
                format!("往復の応答が無い（{id} 回目）")
            } else {
                "入力が一度も処理されない".to_string()
            });
        }
        if now.duration_since(receiver.last_line) > plan.limit {
            return Err("新しい行が届かない".to_string());
        }
        // 入力が処理されない端末を見落とさないように、最初の応答が返るまでは終えない。
        let ending = receiver.answered
            && (totals.stopping.load(Relaxed) || plan.until.is_some_and(|at| now >= at));
        if ending && plan.close {
            break false;
        }
        if ending && !quitting {
            send(format!("!{EXIT_CODE};").as_bytes())?;
            quitting = true;
        }
        if !quitting && receiver.waiting.is_none() && now >= next_ping {
            pings += 1;
            receiver.waiting = Some((pings, if pings == 1 { begun } else { now }));
            send(format!("?{pings};").as_bytes())?;
            next_ping = now + random.about(plan.ping);
        }
        if now >= next_resize {
            // ときどき、ウィンドウの端をドラッグしたときのように続けて変える。
            for _ in 0..if random.below(4) == 0 { 8 } else { 1 } {
                let (cols, rows) = random.size();
                beat.enter("大きさの変更");
                session
                    .resize(cols, rows)
                    .map_err(|e| format!("大きさを変えられない: {e}"))?;
                receiver.term.resize(cols.into(), rows.into());
                totals.resizes.fetch_add(1, Relaxed);
            }
            next_resize = now + random.about(plan.resize);
        }
        beat.enter("受信");
        match session.recv(Duration::from_millis(20)) {
            Some(ReaderEvent::Data { bytes, .. }) => receiver.feed(&bytes, send)?,
            Some(ReaderEvent::Eof { .. }) => break true,
            Some(ReaderEvent::Failed { message, .. }) => {
                return Err(format!("出力を読めない: {message}"));
            }
            None => {
                if matches!(session.child().wait(0), Ok(Some(_)) | Err(_)) {
                    break true;
                }
            }
        }
    };

    if !exited {
        let child = open_process_for_query(session.child().pid()).map_err(|e| e.to_string())?;
        beat.enter("途中で閉じる処理");
        let start = Instant::now();
        drop(session);
        totals.closing.lock().unwrap().record(start.elapsed());
        totals.closed.fetch_add(1, Relaxed);
        return match wait_process(&child, plan.limit.as_millis() as u32) {
            Ok(Some(_)) => Ok(()),
            _ => Err("閉じた後も書き手が残っている".to_string()),
        };
    }
    beat.enter("終わりまで読む処理");
    let released = session.released();
    let finished = session.finish(plan.limit).map_err(|e| e.to_string())?;
    totals.exited.fetch_add(1, Relaxed);
    for (_, bytes) in &finished.tail {
        receiver.feed(bytes, |_| Ok(()))?;
    }
    let code = finished.exit_code;
    if code == Some(writer::UNEXPECTED_INPUT.into()) {
        return Err("頼んでいない入力が書き手に届いた".to_string());
    }
    if !quitting {
        return Err(format!("書き手が途中で終わった（終了コード {code:?}）"));
    }
    if finished.killed || code != Some(EXIT_CODE.into()) {
        return Err(format!("終了コードが違う（{code:?}）"));
    }
    let expected = if released {
        ClosePath::ReleasedThenEof
    } else {
        ClosePath::ClosedWhileReading
    };
    if finished.close_path != expected || finished.tail_dropped_bytes != 0 {
        return Err(format!(
            "読み取りの終わり方が違う（{:?}）",
            finished.close_path
        ));
    }
    receiver.checker.finish()
}
