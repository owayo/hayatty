//! 表示を持たずに、コマンドを疑似コンソールの下で動かして記録する。
//!
//! 流れは次のとおり。
//!
//! - 読むスレッド（`hayatty-pty` の中）が、出力を読んで待ち行列に積む。時刻は、読み取りが戻った時点で付く。
//! - このスレッドが、出力を端末の実装に流して、応答を書き、台本を進める。
//! - 書くスレッドが、出来事をファイルへ書く。ファイルへの書き込みが詰まっても、読む側は止めない。
//!   書き切れなかったぶんは、「抜け」の出来事として残す。

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use hayatty_pty::{
    Backend, ClosePath, EnvPlan, Finished, ReaderEvent, Session, SessionOptions, file_version,
    os_version_string, qpc_frequency, qpc_now, sha256, system_code_pages,
};

use crate::format::{EventBody, ExitReason, Header, ReplyKind, Writer, completeness};
use crate::output::OutputPaths;
pub use crate::output::RecordOutput;
use crate::script::{Script, Step};
use crate::tracker::{Tracker, TrackerKind};

/// 1 秒あたりに返す応答の数の上限。超えたぶんは返さない。
const MAX_REPLIES_PER_SECOND: u32 = 200;

/// 書くスレッドへの待ち行列に積める出来事の数。
const SINK_QUEUE: usize = 8192;

/// 記録の指定。
pub struct RecordOptions {
    pub backend: Backend,
    pub cols: u16,
    pub rows: u16,
    /// コマンドラインの全体。
    pub command_line: String,
    /// プログラムの名前（引数を含まない）。見出しに書く。
    pub program: String,
    /// プログラムの実行ファイルの場所。版を読むのに使う。分からなければ `None`。
    pub program_path: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
    pub env: EnvPlan,
    /// 環境変数の扱いの名前（`product` か `inherit`）。見出しに書く。
    pub env_name: String,
    pub script: Option<Script>,
    pub label: String,
    /// 記録と画面の保存先。
    pub out: RecordOutput,
    /// 台本が終わった後、出力がこの時間だけ途切れたら終える。`None` なら、途切れても終えない。
    pub idle_timeout: Option<Duration>,
    /// この時間が過ぎたら終える。
    pub max_duration: Duration,
    /// 子プロセスが終わった後、残りのクライアントを待つ時間。
    pub clients_timeout: Duration,
    pub tracker: TrackerKind,
    /// パイプのバッファの大きさの希望（0 は OS の既定）と、1 回に読む大きさ。
    pub pipe_buffer: u32,
    pub read_buffer: usize,
}

/// 記録の結果。
#[derive(Debug)]
pub struct RecordSummary {
    pub path: PathBuf,
    pub screen_path: PathBuf,
    pub output_bytes: u64,
    pub reads: u64,
    pub reason: ExitReason,
    pub exit_code: Option<u32>,
    pub completeness: u8,
    pub duration: Duration,
    /// 返した応答の数。種類ごと。
    pub replies: BTreeMap<ReplyKind, u64>,
    /// 答えなかった問い合わせの数。理由ごと。
    pub refused: BTreeMap<String, u64>,
    /// 書き込みが追いつかなかった分と、終了時の出力の上限を超えた分の合計。
    pub dropped_events: u64,
    /// 台本の手順のうち、上限の時間を過ぎて先へ進んだものの数。
    pub script_timeouts: u32,
    /// 台本が記録を打ち切った理由。打ち切っていなければ `None`。
    pub script_abort: Option<String>,
}

/// 書き切れずに落とした区間。
struct GapAcc {
    events: u32,
    bytes: u64,
    from_qpc: i64,
}

/// 出来事をファイルへ書く口。書くのは別のスレッドである。
struct Sink {
    tx: Option<SyncSender<(i64, EventBody)>>,
    thread: Option<JoinHandle<io::Result<()>>>,
    gap: Option<GapAcc>,
    dropped_events: u64,
}

impl Sink {
    fn start(out: &RecordOutput, header: &Header) -> io::Result<(Sink, OutputPaths)> {
        // ファイルを作る所と、見出しを書く所までは、ここで行う。失敗を、始める前に知るためである。
        let (file, paths) = out.open()?;
        let mut writer = Writer::new(io::BufWriter::new(file), header)?;
        writer.flush()?;
        Ok((Sink::with_writer(writer, SINK_QUEUE)?, paths))
    }

    /// 書き先と、待ち行列に積める出来事の数を指定して始める。
    fn with_writer<W: io::Write + Send + 'static>(
        mut writer: Writer<W>,
        queue: usize,
    ) -> io::Result<Sink> {
        let (tx, rx) = sync_channel::<(i64, EventBody)>(queue.max(1));
        let thread = std::thread::Builder::new()
            .name("hrec-writer".to_string())
            .spawn(move || {
                let mut since_flush = 0usize;
                for (qpc, body) in rx {
                    writer.write(qpc, &body)?;
                    since_flush += 1;
                    // 途中で止まっても読めるように、ときどき書き出す。
                    if since_flush >= 64 {
                        writer.flush()?;
                        since_flush = 0;
                    }
                }
                writer.flush()
            })?;
        Ok(Sink {
            tx: Some(tx),
            thread: Some(thread),
            gap: None,
            dropped_events: 0,
        })
    }

    fn push(&mut self, qpc: i64, body: EventBody) {
        let Some(tx) = &self.tx else { return };
        // 先に、たまっている「抜け」を書く。書けなければ、今回の出来事も抜けに足す。
        if let Some(gap) = &mut self.gap {
            let event = EventBody::Gap {
                dropped_events: gap.events,
                dropped_bytes: gap.bytes,
                from_qpc: gap.from_qpc,
            };
            match tx.try_send((qpc, event)) {
                Ok(()) => self.gap = None,
                Err(TrySendError::Full(_)) => {
                    gap.events += 1;
                    if let EventBody::Output(bytes) = &body {
                        gap.bytes += bytes.len() as u64;
                    }
                    self.dropped_events += 1;
                    return;
                }
                Err(TrySendError::Disconnected(_)) => return,
            }
        }
        match tx.try_send((qpc, body)) {
            Ok(()) => {}
            Err(TrySendError::Full((qpc, body))) => {
                self.dropped_events += 1;
                self.gap = Some(GapAcc {
                    events: 1,
                    bytes: match &body {
                        EventBody::Output(bytes) => bytes.len() as u64,
                        _ => 0,
                    },
                    from_qpc: qpc,
                });
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    /// 終了時の抜けと最後の出来事は、書けるまで待つ。
    fn push_blocking(&mut self, qpc: i64, body: EventBody) {
        let Some(tx) = &self.tx else { return };
        if let Some(gap) = self.gap.take() {
            let _ = tx.send((
                qpc,
                EventBody::Gap {
                    dropped_events: gap.events,
                    dropped_bytes: gap.bytes,
                    from_qpc: gap.from_qpc,
                },
            ));
        }
        let _ = tx.send((qpc, body));
    }

    /// 終了処理で読み捨てた出力も、書き手が落とした出力と同じ形式で残す。
    /// すでに書き手に抜けがあれば、push_blocking が先にそちらを書き出す。
    fn write_exit(&mut self, reason: ExitReason, finished: &Finished) -> (ExitReason, u8) {
        let now = qpc_now();
        if let Some(from_qpc) = finished.tail_dropped_from_qpc {
            self.dropped_events += finished.tail_dropped_chunks;
            self.push_blocking(
                now,
                EventBody::Gap {
                    // 記録の形式では、1 区間の件数は 32 ビット。集計には全件を残す。
                    dropped_events: u32::try_from(finished.tail_dropped_chunks).unwrap_or(u32::MAX),
                    dropped_bytes: finished.tail_dropped_bytes,
                    from_qpc,
                },
            );
        }

        // 読み切ったかと、記録に抜けがあるかは別々に残す。読み切っても抜けはあり得る。
        let mut complete = 0;
        if finished.eof_qpc.is_some() && finished.read_error.is_none() {
            complete |= completeness::OUTPUT_DRAINED;
        }
        if finished.killed {
            complete |= completeness::CHILD_KILLED;
        }
        if finished.close_path == ClosePath::ReleasedThenEof {
            complete |= completeness::CLIENTS_WAITED;
        }
        if self.dropped_events > 0 {
            complete |= completeness::HAD_GAP;
        }
        // 子の終了を見届けた後に、残りの出力を読む途中で失敗することもある。
        let reason = if finished.read_error.is_some() {
            ExitReason::RecorderError
        } else {
            reason
        };
        self.push_blocking(
            now,
            EventBody::Exit {
                reason,
                exit_code: finished.exit_code.unwrap_or(u32::MAX),
                completeness: complete,
            },
        );
        (reason, complete)
    }

    fn finish(mut self) -> io::Result<()> {
        self.tx = None;
        match self.thread.take() {
            Some(t) => t
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("書くスレッドが異常終了した"))),
            None => Ok(()),
        }
    }
}

/// 端末の実装が作った応答を、疑似コンソールへ書く。
struct ReplyPump {
    /// 応答の数の上限のための窓。1 秒ごとに数え直す。
    window_start: Instant,
    window_replies: u32,
    /// 返した応答の数。種類ごと。
    replies: BTreeMap<ReplyKind, u64>,
    /// 答えなかった問い合わせの数。理由ごと。
    refused: BTreeMap<String, u64>,
}

impl ReplyPump {
    fn new() -> Self {
        ReplyPump {
            window_start: Instant::now(),
            window_replies: 0,
            replies: BTreeMap::new(),
            refused: BTreeMap::new(),
        }
    }

    /// たまっている応答を取り出して書く。`withhold` が理由を持つときは、書かずに数だけ残す。
    fn pump(
        &mut self,
        tracker: &mut dyn Tracker,
        sink: &mut Sink,
        session: &Session,
        withhold: Option<&str>,
    ) {
        for r in tracker.take_replies() {
            if let Some(why) = withhold {
                *self.refused.entry(why.to_string()).or_insert(0) += 1;
                continue;
            }
            if self.window_start.elapsed() >= Duration::from_secs(1) {
                self.window_start = Instant::now();
                self.window_replies = 0;
            }
            if self.window_replies >= MAX_REPLIES_PER_SECOND {
                *self.refused.entry("rate-limit".to_string()).or_insert(0) += 1;
                continue;
            }
            self.window_replies += 1;
            let queued_qpc = qpc_now();
            if session.write(&r.bytes).is_err() {
                *self.refused.entry("write-failed".to_string()).or_insert(0) += 1;
                continue;
            }
            let written_qpc = qpc_now();
            *self.replies.entry(r.kind).or_insert(0) += 1;
            sink.push(
                written_qpc,
                EventBody::Reply {
                    kind: r.kind,
                    queued_qpc,
                    written_qpc,
                    bytes: r.bytes,
                },
            );
        }
    }
}

/// 台本を進めた結果。
enum Poll {
    Running,
    Done,
    Stop,
    /// 想定と違う画面を見つけた。この先の手順は実行しない。
    Abort,
}

/// 台本を、1 手順ずつ進める。
struct Runner {
    steps: Vec<Step>,
    /// 手順ごとの、台本での行番号。
    lines: Vec<u32>,
    index: usize,
    entered: Instant,
    announced: bool,
    /// `type` の手順で、何文字目まで送ったか。
    typed: usize,
    last_typed: Option<Instant>,
    timeouts: u32,
    /// `forbid` で指定された文字列。画面に現れたら、打ち切る。
    forbidden: Vec<String>,
    /// 画面に現れた、出てはいけない文字列の番号。一度見つけたら、画面から消えても残す。
    tripped: Option<usize>,
    /// 打ち切った理由。
    abort: Option<String>,
}

/// `rows`（画面の行。行末の空白は除いてある）の中に、`needles` のどれかがあるかを調べる。
/// あれば、その番号を返す。
///
/// 1 行の中と、隣り合う 2 行をつないだものの両方を探す。端末の幅で折り返された文字列を、
/// 見逃さないためである。行末の空白は除いてあるので、つなぎ目に空白を 1 つ入れた形も探す。
/// 関係の無い 2 行のつなぎ目が、たまたま文字列に一致することもある。見張りなので、多めに
/// 見つかるぶんには構わない。
fn find_forbidden(needles: &[String], rows: &[String]) -> Option<usize> {
    needles.iter().position(|needle| {
        let needle = needle.as_str();
        if rows.iter().any(|row| row.contains(needle)) {
            return true;
        }
        rows.windows(2).any(|pair| {
            let (a, b) = (pair[0].as_str(), pair[1].as_str());
            if a.is_empty() || b.is_empty() {
                return false;
            }
            format!("{a}{b}").contains(needle) || format!("{a} {b}").contains(needle)
        })
    })
}

impl Runner {
    fn new(script: &Script) -> Self {
        Runner {
            steps: script.steps.clone(),
            lines: script.lines.clone(),
            index: 0,
            entered: Instant::now(),
            announced: false,
            typed: 0,
            last_typed: None,
            timeouts: 0,
            forbidden: Vec::new(),
            tripped: None,
            abort: None,
        }
    }

    /// 画面を更新した直後に呼ぶ。出てはいけない文字列が画面にあれば、覚えておく。
    ///
    /// 台本の進み具合とは別に、出力を画面へ反映するたびに呼ぶこと。次の読み取りで文字列が
    /// 消えても、見つけたことは残る。
    fn watch(&mut self, tracker: &dyn Tracker) {
        if self.tripped.is_none() && !self.forbidden.is_empty() {
            self.tripped = find_forbidden(&self.forbidden, &tracker.screen_rows());
        }
    }

    /// 出てはいけない文字列を、もう見つけているか。見つけた後は、入力も応答も送らない。
    fn is_tripped(&self) -> bool {
        self.tripped.is_some()
    }

    /// いまの手順の、台本での行番号。
    fn line(&self) -> u32 {
        self.lines.get(self.index).copied().unwrap_or(0)
    }

    /// 打ち切る。記録には印だけを残す（文字列の中身は書かない）。理由は、呼んだ側へ返す。
    fn abort_with(&mut self, sink: &mut Sink, marker: &str, reason: String) -> Poll {
        sink.push(
            qpc_now(),
            EventBody::Marker {
                step: self.index as u32,
                text: marker.to_string(),
            },
        );
        self.abort = Some(reason);
        Poll::Abort
    }

    fn advance(&mut self, sink: &mut Sink, note: &str) {
        sink.push(
            qpc_now(),
            EventBody::Marker {
                step: self.index as u32,
                text: note.to_string(),
            },
        );
        self.index += 1;
        self.entered = Instant::now();
        self.announced = false;
        self.typed = 0;
        self.last_typed = None;
    }

    /// 台本を進める。
    ///
    /// `fresh` は、画面が最新かどうかである。届いている出力を全部反映してあり、端末の実装が
    /// ためているぶんも無いときに真になる。偽の間は、画面を根拠にした判定（文字列が現れた、
    /// 消えた）を成立させず、入力も送らない。時間切れの判定だけを行う。
    fn poll(
        &mut self,
        session: &Session,
        tracker: &mut dyn Tracker,
        sink: &mut Sink,
        last_output: Instant,
        fresh: bool,
    ) -> Poll {
        // 待たずに済む手順は、続けて進める。
        loop {
            // 出てはいけない文字列を見つけていれば、この先の手順を 1 つも実行せずに打ち切る。
            // 入力を送る手順（`type` の 1 文字ごとを含む）の前に、必ずここを通る。
            if let Some(n) = self.tripped {
                let reason = format!(
                    "台本の {} 行目の前で、forbid の {} 番目の文字列が画面に出た",
                    self.line(),
                    n + 1
                );
                return self.abort_with(sink, &format!("abort forbid {}", n + 1), reason);
            }
            let Some(step) = self.steps.get(self.index).cloned() else {
                return Poll::Done;
            };
            if !self.announced {
                self.announced = true;
                self.entered = Instant::now();
                sink.push(
                    qpc_now(),
                    EventBody::Marker {
                        step: self.index as u32,
                        text: format!("begin {}", step.describe()),
                    },
                );
            }
            let waited = self.entered.elapsed();
            // 入力を書く。書けなかったら偽を返す。相手がどこまで受け取ったかが分からなくなるので、
            // 呼んだ側は、台本を打ち切る。
            let send = |sink: &mut Sink, bytes: &[u8]| -> bool {
                let ok = session.write(bytes).is_ok();
                sink.push(
                    qpc_now(),
                    EventBody::Input {
                        source: 1,
                        bytes: if ok { bytes.len() as u32 } else { 0 },
                    },
                );
                ok
            };
            let write_failed = |line: u32| {
                format!(
                    "台本の {line} 行目: 入力を書けなかった。相手が、どこまで受け取ったかが分からない"
                )
            };
            match step {
                Step::WaitQuiet {
                    quiet_ms,
                    timeout_ms,
                } => {
                    // 手順に入ってからの時間と、最後の出力からの時間の、短いほうで判定する。
                    let quiet = last_output.elapsed().min(waited);
                    if quiet >= Duration::from_millis(quiet_ms) {
                        self.advance(sink, "end");
                    } else if waited >= Duration::from_millis(timeout_ms) {
                        self.timeouts += 1;
                        self.advance(sink, "timeout");
                    } else {
                        return Poll::Running;
                    }
                }
                Step::WaitText { text, timeout_ms } => {
                    if fresh && tracker.screen_contains(&text) {
                        self.advance(sink, "end");
                    } else if waited >= Duration::from_millis(timeout_ms) {
                        self.timeouts += 1;
                        self.advance(sink, "timeout");
                    } else {
                        return Poll::Running;
                    }
                }
                Step::Expect { text, timeout_ms } => {
                    if fresh && tracker.screen_contains(&text) {
                        self.advance(sink, "end");
                    } else if waited >= Duration::from_millis(timeout_ms) {
                        let reason = format!(
                            "台本の {} 行目（expect）: 待っていた文字列が、{timeout_ms} ms 待っても画面に出なかった",
                            self.line()
                        );
                        return self.abort_with(sink, "abort expect-timeout", reason);
                    } else {
                        return Poll::Running;
                    }
                }
                Step::ExpectGone { text, timeout_ms } => {
                    if fresh && !tracker.screen_contains(&text) {
                        self.advance(sink, "end");
                    } else if waited >= Duration::from_millis(timeout_ms) {
                        let reason = format!(
                            "台本の {} 行目（expect-gone）: 消えるはずの文字列が、{timeout_ms} ms 待っても画面に残っていた",
                            self.line()
                        );
                        return self.abort_with(sink, "abort expect-gone-timeout", reason);
                    } else {
                        return Poll::Running;
                    }
                }
                Step::Forbid { text } => {
                    self.forbidden.push(text);
                    // 見張る文字列が増えた。いまの画面を、次の手順の前に確かめる。
                    self.watch(&*tracker);
                    self.advance(sink, "end");
                }
                Step::Send { bytes } => {
                    if !fresh {
                        return Poll::Running;
                    }
                    if !send(sink, &bytes) {
                        let reason = write_failed(self.line());
                        return self.abort_with(sink, "abort write-failed", reason);
                    }
                    self.advance(sink, "end");
                }
                Step::Key { bytes, .. } => {
                    if !fresh {
                        return Poll::Running;
                    }
                    if !send(sink, &bytes) {
                        let reason = write_failed(self.line());
                        return self.abort_with(sink, "abort write-failed", reason);
                    }
                    self.advance(sink, "end");
                }
                Step::Type { text, interval_ms } => {
                    let due = self
                        .last_typed
                        .is_none_or(|t| t.elapsed() >= Duration::from_millis(interval_ms));
                    if !due || !fresh {
                        return Poll::Running;
                    }
                    match text.chars().nth(self.typed) {
                        Some(c) => {
                            let mut buf = [0u8; 4];
                            if !send(sink, c.encode_utf8(&mut buf).as_bytes()) {
                                let reason = write_failed(self.line());
                                return self.abort_with(sink, "abort write-failed", reason);
                            }
                            self.typed += 1;
                            self.last_typed = Some(Instant::now());
                            return Poll::Running;
                        }
                        None => self.advance(sink, "end"),
                    }
                }
                Step::Resize { cols, rows } => {
                    if !fresh {
                        return Poll::Running;
                    }
                    if session.resize(cols, rows).is_err() {
                        // 相手の大きさが変わっていない。画面を追う側だけを変えると、折り返しの
                        // 位置がずれて、見張りが当てにならなくなる。
                        let reason = format!(
                            "台本の {} 行目: 画面の大きさを変えられなかった",
                            self.line()
                        );
                        return self.abort_with(sink, "abort resize-failed", reason);
                    }
                    tracker.resize(cols, rows);
                    sink.push(qpc_now(), EventBody::Resize { cols, rows });
                    // 並べ直しで、行の中身が変わる。出てはいけない文字列を、確かめ直す。
                    self.watch(&*tracker);
                    self.advance(sink, "end");
                    // 相手が描き直した出力を受け取るまで、次の入力を送らない。
                    return Poll::Running;
                }
                Step::Sleep { ms } => {
                    if waited >= Duration::from_millis(ms) {
                        self.advance(sink, "end");
                    } else {
                        return Poll::Running;
                    }
                }
                Step::Stop => {
                    self.advance(sink, "end");
                    return Poll::Stop;
                }
            }
        }
    }
}

/// 1970-01-01 からの秒数を、`年月日-時分秒`（UTC）の文字列にする。
pub fn timestamp(unix_secs: u64) -> String {
    let days = unix_secs / 86_400;
    let secs = unix_secs % 86_400;
    // グレゴリオ暦の日付への変換（1970-01-01 からの日数を、年・月・日に直す）。
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// ファイルの名前に使える文字だけにする。
pub fn safe_name(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "recording".to_string()
    } else {
        cleaned
    }
}

/// プログラムの名前から、実行ファイルの場所を探す。`PATH` と、よくある拡張子を見る。
pub fn find_program(name: &str) -> Option<PathBuf> {
    let direct = PathBuf::from(name);
    if direct.components().count() > 1 {
        return direct.exists().then_some(direct);
    }
    let extensions = ["", ".exe", ".cmd", ".bat", ".com"];
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        for ext in extensions {
            let candidate = dir.join(format!("{name}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn header_for(options: &RecordOptions, session: &Session, tracker: &dyn Tracker) -> Header {
    let mut h = Header::default();
    let unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let host_exe = options.backend.host_exe();
    let (acp, oemcp) = system_code_pages();
    h.set("format", "hrec")
        .set(
            "recorder",
            format!("hayatty-rec {}", env!("CARGO_PKG_VERSION")),
        )
        .set("created_unix_ms", unix_ms)
        .set("label", &options.label)
        .set("mode", "unattended")
        .set(
            "script_id",
            options.script.as_ref().map_or("none", |s| s.id.as_str()),
        )
        .set(
            "script_steps",
            options.script.as_ref().map_or(0, |s| s.steps.len()),
        )
        .set("program", &options.program)
        .set(
            "program_kind",
            Path::new(&options.program)
                .file_stem()
                .map_or(String::new(), |s| s.to_string_lossy().to_ascii_lowercase()),
        )
        .set(
            "program_version",
            options
                .program_path
                .as_deref()
                .and_then(file_version)
                .unwrap_or_default(),
        )
        .set("cols", options.cols)
        .set("rows", options.rows)
        .set("backend", options.backend.name())
        .set("host_exe", host_exe.display())
        .set(
            "host_version",
            options.backend.host_version().unwrap_or_default(),
        )
        .set(
            "host_sha256",
            sha256::file_hex(&host_exe).unwrap_or_default(),
        )
        .set("host_released", session.released())
        .set("conpty_flags", 0)
        .set("pipe_kind", "anonymous")
        .set("pipe_buffer_requested", options.pipe_buffer)
        .set(
            "pipe_buffer_out_in",
            session
                .output_pipe_buffers
                .map_or(String::new(), |(o, i)| format!("{o}/{i}")),
        )
        .set("read_buffer", options.read_buffer)
        // 新しいコンソールのコードページは、OS の OEM コードページで始まる。
        .set("system_acp", acp)
        .set("system_oemcp", oemcp)
        .set("os_version", os_version_string())
        .set("reply_terminal", tracker.name())
        .set("env", &options.env_name)
        .set(
            "env_set",
            options
                .env
                .set
                .iter()
                .map(|(k, _)| k.as_str())
                .collect::<Vec<_>>()
                .join(","),
        )
        .set("env_removed", session.child().removed_env.join(","))
        .set("qpc_frequency", qpc_frequency())
        .set("start_qpc", session.started_qpc);
    h
}

/// コマンドを疑似コンソールの下で動かして、記録する。
pub fn record_unattended(options: &RecordOptions) -> io::Result<RecordSummary> {
    let mut session_options =
        SessionOptions::new(&options.backend, &options.command_line, &options.env);
    session_options.cols = options.cols;
    session_options.rows = options.rows;
    session_options.cwd = options.cwd.as_deref();
    session_options.pipe_buffer = options.pipe_buffer;
    session_options.read_buffer = options.read_buffer;
    let session = Session::start(&session_options)?;
    let mut tracker = options.tracker.create(options.cols, options.rows);
    let header = header_for(options, &session, tracker.as_ref());
    let (mut sink, paths) = match Sink::start(&options.out, &header) {
        Ok(pair) => pair,
        Err(e) => {
            // 記録を始められない。子プロセスを終わらせてから、誤りを返す。
            let _ = session.finish_with(Duration::ZERO, Duration::from_millis(500));
            return Err(e);
        }
    };
    sink.push(
        session.started_qpc,
        EventBody::Marker {
            step: u32::MAX,
            text: "start".to_string(),
        },
    );

    let mut runner = options.script.as_ref().map(Runner::new);
    let started = Instant::now();
    let mut last_output = Instant::now();
    let (mut output_bytes, mut reads) = (0u64, 0u64);
    let mut pump = ReplyPump::new();
    let mut script_timeouts = 0u32;
    let mut script_abort: Option<String> = None;
    // 台本が打ち切った時点の画面。終わりの処理で画面が変わる前に、写しておく。
    let mut abort_screen: Option<Vec<String>> = None;

    let reason = loop {
        // 画面が最新か。この巡で出力を受け取ったか、端末の実装がためているぶんがあれば、偽にする。
        // 偽の間は、台本は入力を送らない。
        let mut fresh = true;
        match session.recv(Duration::from_millis(5)) {
            Some(ReaderEvent::Data { qpc, bytes }) => {
                fresh = false;
                tracker.feed(&bytes);
                output_bytes += bytes.len() as u64;
                reads += 1;
                sink.push(qpc, EventBody::Output(bytes));
                last_output = Instant::now();
            }
            Some(ReaderEvent::Eof { .. }) => break ExitReason::ChildExited,
            // 読み取りの失敗は、子プロセスの終了とは区別する。
            Some(ReaderEvent::Failed { .. }) => break ExitReason::RecorderError,
            None => {}
        }
        // 同期出力の枠が閉じないまま時間が過ぎていたら、ためてあるぶんを画面へ反映する。
        let settled = tracker.settle();
        if tracker.pending_bytes() > 0 {
            fresh = false;
        }
        // 画面を更新するたびに、出てはいけない文字列を確かめる。応答を書くより先に行う。
        // 見つけた後は、応答も書かない。
        if let Some(r) = &mut runner
            && (!fresh || settled)
        {
            r.watch(tracker.as_ref());
        }
        let blocked = runner.as_ref().is_some_and(Runner::is_tripped);
        pump.pump(
            tracker.as_mut(),
            &mut sink,
            &session,
            blocked.then_some("script-abort"),
        );

        if let Some(r) = &mut runner {
            match r.poll(&session, tracker.as_mut(), &mut sink, last_output, fresh) {
                Poll::Running => {}
                Poll::Done => {
                    script_timeouts = r.timeouts;
                    runner = None;
                    // 台本が終わった時点から、出力の途切れを数え直す。
                    last_output = Instant::now();
                }
                Poll::Stop => {
                    script_timeouts = r.timeouts;
                    break ExitReason::ScriptStop;
                }
                Poll::Abort => {
                    script_timeouts = r.timeouts;
                    script_abort = r.abort.take();
                    abort_screen = Some(tracker.screen_rows());
                    break ExitReason::ScriptAbort;
                }
            }
        }
        // 最長の時間は、出力が続いている間も確かめる。
        if started.elapsed() >= options.max_duration {
            break ExitReason::MaxDuration;
        }
        if !fresh {
            // 続けて届いているぶんを、先に片付ける。
            continue;
        }
        if session.child().wait(0)?.is_some() {
            break ExitReason::ChildExited;
        }
        if let Some(idle) = options.idle_timeout
            && runner.is_none()
            && last_output.elapsed() >= idle
        {
            break ExitReason::IdleTimeout;
        }
    };
    if let Some(r) = &runner {
        script_timeouts = r.timeouts;
    }

    // 終える。子プロセスが自分で終わった場合は、残りのクライアントを待つ。こちらの都合で
    // 終える場合は、子プロセスをすぐに終わらせる。
    let exit_wait = if reason == ExitReason::ChildExited {
        Duration::from_secs(5)
    } else {
        Duration::ZERO
    };
    let mut finished = session.finish_with(exit_wait, options.clients_timeout)?;
    let mut tail_refused = 0u64;
    for (qpc, bytes) in std::mem::take(&mut finished.tail) {
        tracker.feed(&bytes);
        output_bytes += bytes.len() as u64;
        reads += 1;
        sink.push(qpc, EventBody::Output(bytes));
        // 入力はもう閉じてあるので、応答は書けない。数だけ残す。
        tail_refused += tracker.take_replies().len() as u64;
    }
    let ReplyPump {
        replies,
        mut refused,
        ..
    } = pump;
    if tail_refused > 0 {
        *refused.entry("after-exit".to_string()).or_insert(0) += tail_refused;
    }
    for (why, n) in tracker.refused() {
        *refused.entry((*why).to_string()).or_insert(0) += n;
    }

    output_bytes += finished.tail_dropped_bytes;
    reads += finished.tail_dropped_chunks;
    let (reason, complete) = sink.write_exit(reason, &finished);
    let dropped_events = sink.dropped_events;
    sink.finish()?;

    // 最後の画面を、文字のファイルに残す。再生しなくても、何が起きたかを確かめられる。
    let (row, col) = tracker.cursor();
    let mut dump = format!(
        "# {} 列 × {} 行、カーソル（{row}, {col}）、代替画面 {}、端末 {}\n",
        options.cols,
        options.rows,
        if tracker.alternate_screen() {
            "あり"
        } else {
            "なし"
        },
        tracker.name()
    );
    // 台本が打ち切ったときは、その時点の画面を残す。終わりの処理の間に、画面が変わるためである。
    let rows = match abort_screen {
        Some(rows) => {
            dump.push_str("# 台本が記録を打ち切った時点の画面\n");
            rows
        }
        None => tracker.screen_rows(),
    };
    for line in rows {
        dump.push_str(&line);
        dump.push('\n');
    }
    let (path, screen_path) = paths.write_screen(&dump)?;

    Ok(RecordSummary {
        path,
        screen_path,
        output_bytes,
        reads,
        reason,
        exit_code: finished.exit_code,
        completeness: complete,
        duration: started.elapsed(),
        replies,
        refused,
        dropped_events,
        script_timeouts,
        script_abort,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_follow_the_calendar() {
        assert_eq!(timestamp(0), "19700101-000000");
        assert_eq!(timestamp(951_782_400), "20000229-000000");
        assert_eq!(timestamp(1_797_638_399), "20261218-235959");
        assert_eq!(timestamp(1_797_638_400), "20261219-000000");
    }

    /// 合図があるまで、最初の書き込みで止まる書き先。書いたバイト列は、外から読める。
    struct Stalled {
        release: std::sync::mpsc::Receiver<()>,
        progress: std::sync::mpsc::Sender<()>,
        released: bool,
        out: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    }

    impl io::Write for Stalled {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if !self.released {
                self.progress.send(()).unwrap();
                self.release
                    .recv_timeout(Duration::from_secs(15))
                    .expect("書き込み再開の合図");
                self.released = true;
            }
            self.out.lock().unwrap().extend_from_slice(buf);
            self.progress.send(()).unwrap();
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_stalled_writer_leaves_a_gap_event_instead_of_dropping_silently() {
        use crate::format::Recording;

        let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        // 見出しは、止まる前に書いておく。
        let mut header_bytes = Vec::new();
        Writer::new(&mut header_bytes, &Header::default()).unwrap();
        out.lock().unwrap().extend_from_slice(&header_bytes);
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (progress_tx, progress_rx) = std::sync::mpsc::channel();
        let stalled = Stalled {
            release: release_rx,
            progress: progress_tx,
            released: false,
            out: out.clone(),
        };
        // 見出しを書かずに、出来事だけを書く書き手を作る。
        let writer = Writer::resume(stalled, 0);
        let mut sink = Sink::with_writer(writer, 4).unwrap();

        // 最初の 1 件を取り出して書き先で止まった後、待ち行列 4 件を埋めてさらに積む。
        let timeout = Duration::from_secs(15);
        sink.push(0, EventBody::Output(vec![0; 10]));
        progress_rx.recv_timeout(timeout).expect("最初の書き込み");
        for i in 1..20u8 {
            sink.push(i64::from(i), EventBody::Output(vec![i; 10]));
        }
        let dropped = sink.dropped_events;
        assert_eq!(dropped, 15);
        // 受理した 5 件が書かれ、待ち行列が空になってから次の出力を積む。
        release_tx.send(()).unwrap();
        let deadline = Instant::now() + timeout;
        while Recording::parse(&out.lock().unwrap()).unwrap().events.len() < 5 {
            progress_rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("受理した 5 件の書き込み");
        }
        sink.push(100, EventBody::Output(b"after".to_vec()));
        sink.push_blocking(
            101,
            EventBody::Exit {
                reason: ExitReason::ChildExited,
                exit_code: 0,
                completeness: completeness::HAD_GAP,
            },
        );
        sink.finish().unwrap();

        let rec = Recording::parse(&out.lock().unwrap()).unwrap();
        let kept: Vec<&EventBody> = rec.events.iter().map(|e| &e.body).collect();
        let outputs = kept
            .iter()
            .filter(|b| matches!(b, EventBody::Output(_)))
            .count() as u64;
        let gaps: Vec<(u32, u64)> = kept
            .iter()
            .filter_map(|b| match b {
                EventBody::Gap {
                    dropped_events,
                    dropped_bytes,
                    ..
                } => Some((*dropped_events, *dropped_bytes)),
                _ => None,
            })
            .collect();
        // 落とした数は、抜けの出来事に全部残っている。落としたのは、出力の出来事だけである。
        assert_eq!(gaps.iter().map(|g| u64::from(g.0)).sum::<u64>(), dropped);
        assert_eq!(gaps.iter().map(|g| g.1).sum::<u64>(), dropped * 10);
        assert_eq!(outputs + dropped, 21);
        // 抜けは、落とした所に入る。その後の出力と、終わりの出来事は残る。
        let gap_at = kept
            .iter()
            .position(|b| matches!(b, EventBody::Gap { .. }))
            .unwrap();
        assert!(matches!(kept[gap_at + 1], EventBody::Output(b) if b == b"after"));
        assert!(matches!(kept.last(), Some(EventBody::Exit { .. })));
        // 通し番号は、ファイルに書いた順に続く。
        for (i, e) in rec.events.iter().enumerate() {
            assert_eq!(e.seq, i as u64);
        }
    }

    fn finished_session() -> Finished {
        Finished {
            exit_code: Some(0),
            killed: false,
            tail: Vec::new(),
            tail_dropped_chunks: 0,
            tail_dropped_bytes: 0,
            tail_dropped_from_qpc: None,
            child_exit_qpc: 10,
            host_exit_qpc: None,
            eof_qpc: Some(20),
            close_path: ClosePath::ReleasedThenEof,
            read_error: None,
            read_failed_qpc: None,
            child_cpu: None,
            host_cpu: None,
            child_exit_time: None,
            host_exit_time: None,
            eof_time: None,
            reader_cpu: None,
        }
    }

    #[test]
    fn a_truncated_tail_is_recorded_after_any_pending_writer_gap() {
        // 書き手が落とした分と、終了処理で読み捨てた分の両方が残る。
        let (tx, rx) = sync_channel(4);
        let mut sink = Sink {
            tx: Some(tx),
            thread: None,
            gap: Some(GapAcc {
                events: 1,
                bytes: 5,
                from_qpc: 11,
            }),
            dropped_events: 1,
        };
        let mut finished = finished_session();
        finished.tail_dropped_chunks = 3;
        finished.tail_dropped_bytes = 17;
        finished.tail_dropped_from_qpc = Some(12);
        let (reason, complete) = sink.write_exit(ExitReason::ChildExited, &finished);
        assert_eq!(sink.dropped_events, 4);
        assert_eq!(reason, ExitReason::ChildExited);
        assert_eq!(
            complete,
            completeness::OUTPUT_DRAINED | completeness::CLIENTS_WAITED | completeness::HAD_GAP
        );
        let events: Vec<_> = rx.try_iter().map(|(_, body)| body).collect();
        assert_eq!(
            events,
            [
                EventBody::Gap {
                    dropped_events: 1,
                    dropped_bytes: 5,
                    from_qpc: 11
                },
                EventBody::Gap {
                    dropped_events: 3,
                    dropped_bytes: 17,
                    from_qpc: 12
                },
                EventBody::Exit {
                    reason,
                    exit_code: 0,
                    completeness: complete
                },
            ]
        );
    }

    #[test]
    fn a_read_failure_after_child_exit_is_not_a_clean_exit() {
        let (tx, rx) = sync_channel(2);
        let mut sink = Sink {
            tx: Some(tx),
            thread: None,
            gap: None,
            dropped_events: 0,
        };
        let mut finished = finished_session();
        finished.eof_qpc = None;
        finished.close_path = ClosePath::ReadFailed;
        finished.read_error = Some("読み取り失敗".to_string());
        finished.read_failed_qpc = Some(15);
        assert_eq!(
            sink.write_exit(ExitReason::ChildExited, &finished),
            (ExitReason::RecorderError, 0)
        );
        assert_eq!(
            rx.try_recv().unwrap().1,
            EventBody::Exit {
                reason: ExitReason::RecorderError,
                exit_code: 0,
                completeness: 0
            }
        );
    }

    fn rows(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn forbidden_text_is_found_within_a_row_and_across_a_wrap() {
        let needles = vec!["Do you trust".to_string(), "Update now".to_string()];
        // 1 行の中。
        assert_eq!(
            find_forbidden(&needles, &rows(&["", "  1. Update now (runs x)", ""])),
            Some(1)
        );
        // 端末の幅で折り返された文字列。語の途中で切れた場合と、空白で切れた場合。
        assert_eq!(
            find_forbidden(&needles, &rows(&["xxxx Do you tr", "ust this folder?"])),
            Some(0)
        );
        assert_eq!(
            find_forbidden(&needles, &rows(&["xxxx Do you", "trust this folder?"])),
            Some(0)
        );
        // 無ければ、見つからない。空の行をはさんだ 2 行は、つながない。
        assert_eq!(
            find_forbidden(&needles, &rows(&["Do you", "", "trust"])),
            None
        );
        assert_eq!(find_forbidden(&needles, &rows(&["hello", "world"])), None);
        assert_eq!(find_forbidden(&[], &rows(&["Do you trust"])), None);
    }

    #[test]
    fn a_forbidden_text_stays_found_after_it_leaves_the_screen() {
        use crate::tracker::AlacrittyTracker;

        let script = crate::script::parse("stop\n").unwrap();
        let mut runner = Runner::new(&script);
        runner.forbidden.push("Update now".to_string());
        let mut tracker = AlacrittyTracker::new(40, 5, true);

        tracker.feed(b"ready\r\n");
        runner.watch(&tracker);
        assert!(!runner.is_tripped());

        // 問いかけが出る。
        tracker.feed(b"> 1. Update now\r\n");
        runner.watch(&tracker);
        assert!(runner.is_tripped());

        // 次の出力で、画面から消える。見つけたことは残る。
        tracker.feed(b"\x1b[2J\x1b[Hready\r\n");
        assert!(!tracker.screen_contains("Update now"));
        runner.watch(&tracker);
        assert!(runner.is_tripped());
        assert_eq!(runner.tripped, Some(0));
    }

    #[test]
    fn names_are_made_safe_for_files() {
        assert_eq!(safe_name("cargo build"), "cargo_build");
        assert_eq!(safe_name("git-log_1"), "git-log_1");
        assert_eq!(safe_name("日本語/..\\x"), "_______x");
        assert_eq!(safe_name(""), "recording");
    }
}
