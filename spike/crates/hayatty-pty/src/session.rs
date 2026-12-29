//! 疑似コンソールと子プロセスの 1 組を、決まった手順で始めて終える。
//!
//! 手順は次のとおり（設計文書 05 の 8 章と、技術検証で決めた順）。
//!
//! 1. 疑似コンソールを作る。
//! 2. 出力を読むスレッドを始める。
//! 3. 子プロセスを起動する。
//! 4. 要らなくなったパイプの端を閉じる。
//! 5. 疑似コンソールへの参照を手放す（手放す関数がある版だけ）。
//! 6. 読み書きする。
//! 7. 最後のクライアントが終わると、実体のプロセスが終わり、出力のパイプが閉じる。終わりまで読む。
//! 8. 入力のパイプを閉じ、疑似コンソールを閉じる。
//!
//! 手放す関数が無い版では、7 の「終わり」が自分からは来ない。その場合は、読むスレッドを
//! 動かしたまま、別の所から閉じる。読み手のいない状態で閉じると、閉じる処理が戻らないことがある。
//!
//! 入力のパイプを 7 より前に閉じてはいけない。端末の側が入力を閉じると、疑似コンソールは
//! その場で終わり、まだ動いているクライアントは終了させられる（OS 標準と同梱版の両方で確かめた）。
//!
//! 終わり方について、守っていることが 3 つある。
//!
//! - 出力を受け取らずに閉じるとき（起動の失敗と、[`Session::finish`] を通らずに捨てられたとき）は、
//!   閉じる前に、受け取る側を手放す。読むスレッドは、待ち行列がいっぱいだと、積めるようになるまで
//!   待つ。その間は出力を読まないので、古い Windows では、閉じる処理が戻らない
//! - 終える手順の中の待ちは、出力が途切れずに続いても、決めた間隔で期限を確かめる
//! - 読み取りの失敗は、出力の終わり（EOF）として扱わない。出力がどこまで届いたかは、分からない

use std::cell::RefCell;
use std::io;
use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::conpty::{Backend, PseudoConsole};
use crate::handle::{
    OwnedHandle, ReadOutcome, pipe_buffer_sizes, qpc_frequency, qpc_now, read, system_time_100ns,
    write_all,
};
use crate::process::{
    Child, CpuTimes, EnvPlan, HostProcess, SpawnOptions, current_thread_cpu_times, spawn,
};

/// 読むスレッドから届く出来事。
#[derive(Debug)]
pub enum ReaderEvent {
    /// 読めたバイト列。`qpc` は、読み取りが戻った時点の高精度カウンタの値。
    Data { qpc: i64, bytes: Vec<u8> },
    /// 出力のパイプが閉じた。これ以上は来ない。
    Eof { qpc: i64 },
    /// 読み取りが失敗した。これ以上は来ない。
    Failed { qpc: i64, message: String },
}

/// 出力を、読むスレッドの上で受け取るもの。
///
/// ふつうは、読んだ出力を待ち行列に積んで、別のスレッドが受け取る（[`Session::recv`]）。これを
/// 渡すと、待ち行列を通さずに、読むスレッドがその場で呼ぶ。読むだけの速さを測るときと、読むことと
/// 解釈することを同じスレッドで行うときに使う。
pub trait OutputSink: Send + 'static {
    /// 読めた出力。`qpc` は、読み取りが戻った時点の高精度カウンタの値。
    fn data(&mut self, qpc: i64, bytes: &[u8]);

    /// 出力のパイプが閉じたか、読み取りが失敗した。これ以上は呼ばれない。
    fn end(self: Box<Self>, qpc: i64);
}

/// 始め方の指定。
pub struct SessionOptions<'a> {
    pub backend: &'a Backend,
    pub cols: u16,
    pub rows: u16,
    /// `CreatePseudoConsole` の `dwFlags`。ふつうは 0。
    pub flags: u32,
    /// パイプのバッファの大きさの希望（0 は OS の既定）。
    pub pipe_buffer: u32,
    /// 計測用に実体のプロセスを探し、PID、CPU 時間と終了時刻を取得する。既定では探さない。
    pub track_host: bool,
    /// 1 回の読み取りに使うバッファの大きさ。
    pub read_buffer: usize,
    /// 読むスレッドから受け取り側への待ち行列に、何個までためるか。あふれる間、読むスレッドは待つ。
    /// 出力を直接受け取る OutputSink を渡した場合は使わない。
    pub queue_chunks: usize,
    pub command_line: &'a str,
    pub cwd: Option<&'a Path>,
    pub env: &'a EnvPlan,
    pub priority_class: u32,
    /// 参照を手放す関数があっても使わない。手放せない版の手順を試すための指定。
    pub never_release: bool,
}

impl<'a> SessionOptions<'a> {
    /// よく使う値で埋めた指定。
    pub fn new(backend: &'a Backend, command_line: &'a str, env: &'a EnvPlan) -> Self {
        SessionOptions {
            backend,
            cols: 120,
            rows: 40,
            flags: 0,
            pipe_buffer: 0,
            track_host: false,
            read_buffer: 64 * 1024,
            queue_chunks: 4096,
            command_line,
            cwd: None,
            env,
            priority_class: 0,
            never_release: false,
        }
    }
}

/// 終える手順の間にためておく出力（[`Finished::tail`]）の上限。バイト数で数える。
///
/// 終える手順の間も、出力は受け取り続ける。子プロセスが出力を止めないと、ためる量に限りが無い。
/// 上限を超えた後の出力は、ためずに捨てて、捨てた量だけを残す（[`Finished::tail_dropped_bytes`]）。
/// 記録の道具が、ためた出力を記録の末尾に足すので、上限は大きくしてある。
pub const TAIL_MAX_BYTES: usize = 64 * 1024 * 1024;

/// 出力が途切れずに続いているときに、受け取りをいったん区切る間隔。
///
/// 区切るたびに、呼び出し元が、自分の期限（子プロセスの終了の待ち時間など）を確かめる。
const DRAIN_SLICE: Duration = Duration::from_millis(20);

/// 終わったときに、出力のパイプがどう閉じたか。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClosePath {
    /// 参照を手放してあり、最後のクライアントが終わった後、パイプが自分から閉じた。
    ReleasedThenEof,
    /// 読むスレッドを動かしたまま閉じて、パイプが閉じた。
    ClosedWhileReading,
    /// 閉じた後も、決めた時間のうちに「終わり」が届かなかった。
    EofTimedOut,
    /// 出力の読み取りが失敗した。パイプが閉じたのではない。出力が終わりまで届いたかは、分からない。
    ReadFailed,
}

/// 終えた結果。
#[derive(Debug)]
pub struct Finished {
    /// 子プロセスの終了コード。
    pub exit_code: Option<u32>,
    /// 待ち時間を過ぎたので、子プロセスを強制的に終わらせた。
    pub killed: bool,
    /// 終える手順の間に読めた出力。ためるのは、[`TAIL_MAX_BYTES`] までである。
    pub tail: Vec<(i64, Vec<u8>)>,
    /// 上限を超えたので、`tail` にためずに捨てた出力の、読み取りの回数とバイト数。0 でなければ、
    /// `tail` は、終わりのほうが欠けている（途中に穴は無い）。
    pub tail_dropped_chunks: u64,
    pub tail_dropped_bytes: u64,
    /// 上限を超えて最初に捨てた出力の読み取り時刻。記録に抜けの始まりを残すために使う。
    pub tail_dropped_from_qpc: Option<i64>,
    /// 子プロセスが終わったと分かった時点。
    pub child_exit_qpc: i64,
    /// 実体のプロセスが終わったと分かった時点。見つけられなかったか、終わらなかったら `None`。
    pub host_exit_qpc: Option<i64>,
    /// 出力のパイプが閉じた時点。読み取りが失敗して終わった場合は、`None` である。
    pub eof_qpc: Option<i64>,
    pub close_path: ClosePath,
    /// 読み取りの失敗の内容。
    pub read_error: Option<String>,
    /// 読み取りが失敗した時点。
    pub read_failed_qpc: Option<i64>,
    /// 子プロセスと、実体のプロセスが使った CPU 時間。
    pub child_cpu: Option<CpuTimes>,
    pub host_cpu: Option<CpuTimes>,
    /// OS が記録した、子プロセスと実体のプロセスの終了時刻（1601-01-01 からの 100 ナノ秒の数）。
    pub child_exit_time: Option<u64>,
    pub host_exit_time: Option<u64>,
    /// 出力のパイプが閉じた時刻。上の 2 つと同じ時計に直した値。
    pub eof_time: Option<u64>,
    /// 読むスレッドが使った CPU 時間。スレッドが終わらなかったら `None`。
    pub reader_cpu: Option<CpuTimes>,
}

/// 出力の読み取りが、どこまで進んだか。
///
/// 出力のパイプが閉じた場合（EOF）と、読み取りが失敗した場合を、分けて持つ。どちらも「これ以上は
/// 来ない」ことは同じだが、失敗の場合は、出力が終わりまで届いたとは言えない。
#[derive(Clone, Debug, PartialEq, Eq)]
enum ReadEnd {
    /// まだ読んでいる。
    Open,
    /// 出力のパイプが閉じた。
    Eof { qpc: i64 },
    /// 読み取りが失敗した。
    Failed { qpc: i64, message: String },
}

/// 終える手順の間に読めた出力。ためる量に上限がある。
struct Tail {
    chunks: Vec<(i64, Vec<u8>)>,
    bytes: usize,
    limit: usize,
    dropped_chunks: u64,
    dropped_bytes: u64,
    dropped_from_qpc: Option<i64>,
}

impl Tail {
    fn new(limit: usize) -> Self {
        Tail {
            chunks: Vec::new(),
            bytes: 0,
            limit,
            dropped_chunks: 0,
            dropped_bytes: 0,
            dropped_from_qpc: None,
        }
    }

    /// 読めた出力を足す。上限を超えるぶんは、ためずに数える。
    ///
    /// 1 つ捨てたら、その後に来たものも捨てる。小さい出力なら上限に収まる場合でも、ためない。
    /// ためた出力が、途中に穴の無い、先頭からの並びになるようにするためである。
    fn push(&mut self, qpc: i64, bytes: Vec<u8>) {
        if self.dropped_chunks == 0 && bytes.len() <= self.limit - self.bytes {
            self.bytes += bytes.len();
            self.chunks.push((qpc, bytes));
        } else {
            self.dropped_from_qpc.get_or_insert(qpc);
            self.dropped_chunks += 1;
            self.dropped_bytes += bytes.len() as u64;
        }
    }
}

/// 期限。待つ時間が長すぎて、時刻として表せないときは、期限なしになる。
#[derive(Clone, Copy)]
struct Deadline(Option<Instant>);

impl Deadline {
    fn after(timeout: Duration) -> Self {
        Deadline(Instant::now().checked_add(timeout))
    }

    fn passed(self) -> bool {
        self.0.is_some_and(|at| Instant::now() >= at)
    }

    /// いまから `slice` だけ後と、期限の、早いほう。
    fn slice_end(self, slice: Duration) -> Instant {
        let end = Instant::now() + slice;
        self.0.map_or(end, |at| at.min(end))
    }
}

/// 読むスレッドからの出来事を受け取って、出力を `tail` にためる。
///
/// 最初の 1 つは、`wait` だけ待つ。続けて届いているぶんは、待たずに受け取る。`until` を過ぎたら、
/// まだ届いていても戻る。出力が途切れずに続いても、呼び出し元は、戻ってきた所で、自分の期限を
/// 確かめられる。出力の終わりか、読み取りの失敗を受け取ったら、そこで戻る。
///
/// `recv` は、決めた時間だけ待って、出来事を 1 つ返す（[`Session::recv`]）。
fn drain_events(
    mut recv: impl FnMut(Duration) -> Option<ReaderEvent>,
    wait: Duration,
    until: Instant,
    tail: &mut Tail,
) {
    let mut wait = wait.min(until.saturating_duration_since(Instant::now()));
    loop {
        match recv(wait) {
            Some(ReaderEvent::Data { qpc, bytes }) => tail.push(qpc, bytes),
            Some(ReaderEvent::Eof { .. } | ReaderEvent::Failed { .. }) | None => return,
        }
        if Instant::now() >= until {
            return;
        }
        wait = Duration::ZERO;
    }
}

/// 出力のパイプがどう閉じたかを、読み取りの終わり方から決める。
///
/// `closed_while_reading` は、出力が終わる前に、こちらから疑似コンソールを閉じたか。
fn close_path_for(end: &ReadEnd, released: bool, closed_while_reading: bool) -> ClosePath {
    match end {
        // 読み取りの失敗は、出力の終わりではない。参照を手放してあっても、「自分から閉じた」とは
        // 言えない。
        ReadEnd::Failed { .. } => ClosePath::ReadFailed,
        ReadEnd::Eof { .. } if closed_while_reading => ClosePath::ClosedWhileReading,
        ReadEnd::Eof { .. } if released => ClosePath::ReleasedThenEof,
        ReadEnd::Eof { .. } | ReadEnd::Open => ClosePath::EofTimedOut,
    }
}

/// 受け取る側を手放してから、`close` を呼ぶ。出力を受け取らずに、疑似コンソールを閉じるときに使う。
///
/// 読むスレッドは、待ち行列がいっぱいだと、積めるようになるまで待つ。その間は、出力を読まない。
/// 古い Windows の閉じる処理は、出力が読み切られるまで戻らないので、受け取る側を持ったまま閉じると、
/// 互いに待ち合って止まる。受け取る側が無くなれば、読むスレッドは、積むのをやめて、終わりまで
/// 読み捨てる（[`reader_loop`]）。
fn close_after_detaching<T>(events: Option<Receiver<T>>, close: impl FnOnce()) {
    drop(events);
    close();
}

/// 動いている 1 組。
pub struct Session {
    pc: Option<PseudoConsole>,
    input: Option<OwnedHandle>,
    child: Child,
    reader: Option<JoinHandle<Option<CpuTimes>>>,
    /// 読むスレッドからの出来事を受け取る口。出力を受け取らずに閉じるときに、先に手放す。
    events: Option<Receiver<ReaderEvent>>,
    released: bool,
    /// 読み取りがどう終わったか。受け取り側が「終わり」の出来事を先に受け取っても、ここに残る。
    read_end: RefCell<ReadEnd>,
    /// 始めた時点の高精度カウンタの値と、同じ時点の時刻（1601-01-01 からの 100 ナノ秒の数）。
    pub started_qpc: i64,
    pub started_time: u64,
    /// 出力のパイプ（端末が読む側）のバッファの大きさ（出る側, 入る側）。OS が実際に割り当てた値。
    pub output_pipe_buffers: Option<(u32, u32)>,
}

/// 読むスレッドの本体。返り値は、このスレッドが使った CPU 時間。
fn reader_loop(
    output: OwnedHandle,
    read_buffer: usize,
    tx: SyncSender<ReaderEvent>,
    mut sink: Option<Box<dyn OutputSink>>,
) -> Option<CpuTimes> {
    let mut buf = vec![0u8; read_buffer.max(16)];
    // 受け取り側がいなくなっても、終わりまで読み続ける。読むのを止めると、疑似コンソールが
    // 閉じられなくなる。
    let mut listening = true;
    let last = loop {
        match read(&output, &mut buf) {
            Ok(ReadOutcome::Data(0)) => {}
            Ok(ReadOutcome::Data(n)) => {
                let qpc = qpc_now();
                if let Some(sink) = &mut sink {
                    sink.data(qpc, &buf[..n]);
                } else if listening
                    && tx
                        .send(ReaderEvent::Data {
                            qpc,
                            bytes: buf[..n].to_vec(),
                        })
                        .is_err()
                {
                    listening = false;
                }
            }
            Ok(ReadOutcome::Eof) => break ReaderEvent::Eof { qpc: qpc_now() },
            Err(e) => {
                break ReaderEvent::Failed {
                    qpc: qpc_now(),
                    message: e.to_string(),
                };
            }
        }
    };
    let qpc = match &last {
        ReaderEvent::Eof { qpc }
        | ReaderEvent::Failed { qpc, .. }
        | ReaderEvent::Data { qpc, .. } => *qpc,
    };
    // 受け取るものの後始末を先に済ませてから、「終わり」を知らせる。知らせを受けた側が、
    // 後始末の結果をすぐ読めるようにするためである。
    if let Some(sink) = sink {
        sink.end(qpc);
    }
    let cpu = Some(current_thread_cpu_times());
    let _ = tx.send(last);
    cpu
}

impl Session {
    pub fn start(options: &SessionOptions<'_>) -> io::Result<Session> {
        Session::start_with_sink(options, None)
    }

    /// 始める。`sink` を渡すと、出力は待ち行列を通らず、読むスレッドがその場で `sink` に渡す。
    /// その場合、[`Session::recv`] には「終わり」と失敗だけが届く。
    pub fn start_with_sink(
        options: &SessionOptions<'_>,
        sink: Option<Box<dyn OutputSink>>,
    ) -> io::Result<Session> {
        let (mut pc, ends) = PseudoConsole::create_with_tracking(
            options.backend,
            options.cols,
            options.rows,
            options.flags,
            options.pipe_buffer,
            options.track_host,
        )?;
        // 直接受け取る場合にキューへ送るのは、最後の Eof か Failed の 1 件だけ。
        let slots = if sink.is_some() {
            1
        } else {
            options.queue_chunks.max(1)
        };
        let (tx, events) = sync_channel(slots);
        let read_buffer = options.read_buffer;
        let output = ends.output;
        let output_pipe_buffers = pipe_buffer_sizes(&output);
        let reader = std::thread::Builder::new()
            .name("pty-reader".to_string())
            .spawn(move || reader_loop(output, read_buffer, tx, sink))?;
        let started_qpc = qpc_now();
        let started_time = system_time_100ns();
        let spawned = spawn(
            &pc,
            &SpawnOptions {
                command_line: options.command_line,
                cwd: options.cwd,
                env: options.env,
                priority_class: options.priority_class,
            },
        );
        let child = match spawned {
            Ok(child) => child,
            Err(e) => {
                // 起動できなかった。出力は、もう受け取らない。受け取る側を手放してから閉じる。
                // 閉じれば、読むスレッドに「終わり」が届いて、読むスレッドが終わる。
                close_after_detaching(Some(events), || pc.close());
                let _ = reader.join();
                return Err(e);
            }
        };
        pc.close_pty_ends();
        let released = if options.never_release {
            false
        } else {
            pc.release().unwrap_or(false)
        };
        Ok(Session {
            pc: Some(pc),
            input: Some(ends.input),
            child,
            reader: Some(reader),
            events: Some(events),
            released,
            read_end: RefCell::new(ReadEnd::Open),
            started_qpc,
            started_time,
            output_pipe_buffers,
        })
    }

    pub fn child(&self) -> &Child {
        &self.child
    }

    pub fn host(&self) -> Option<&HostProcess> {
        self.pc.as_ref().and_then(|pc| pc.host())
    }

    pub fn console(&self) -> Option<&PseudoConsole> {
        self.pc.as_ref()
    }

    /// 参照を手放してあるか。
    pub fn released(&self) -> bool {
        self.released
    }

    /// 疑似コンソールへ書く（キー入力や、問い合わせへの応答）。
    pub fn write(&self, bytes: &[u8]) -> io::Result<()> {
        match &self.input {
            Some(input) => write_all(input, bytes),
            None => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                crate::PtyError::InputClosed,
            )),
        }
    }

    /// 入力のパイプを閉じる。返り値は、開いていたか。
    ///
    /// 閉じると、疑似コンソールはその場で終わり、動いているクライアントは終了させられる。
    /// ふつうは使わない。その動きを確かめる調査のためにある。
    pub fn close_input(&mut self) -> bool {
        self.input.take().is_some()
    }

    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        match &self.pc {
            Some(pc) => pc.resize(cols, rows),
            None => Ok(()),
        }
    }

    /// 読むスレッドからの出来事を、`timeout` だけ待って受け取る。
    ///
    /// 「終わり」と失敗は 1 回だけ届く。届いた後は、何も来ない。
    pub fn recv(&self, timeout: Duration) -> Option<ReaderEvent> {
        match self.events.as_ref()?.recv_timeout(timeout) {
            Ok(ev) => {
                match &ev {
                    ReaderEvent::Data { .. } => {}
                    ReaderEvent::Eof { qpc } => {
                        *self.read_end.borrow_mut() = ReadEnd::Eof { qpc: *qpc };
                    }
                    // 失敗は、出力の終わりとは別に覚える。
                    ReaderEvent::Failed { qpc, message } => {
                        *self.read_end.borrow_mut() = ReadEnd::Failed {
                            qpc: *qpc,
                            message: message.clone(),
                        };
                    }
                }
                Some(ev)
            }
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => None,
        }
    }

    /// 出力がもう来ないことを、受け取ったか。
    ///
    /// 出力のパイプが閉じた場合と、読み取りが失敗した場合の、どちらでも真になる。失敗だったかは、
    /// [`Self::read_error`] で分かる。
    pub fn output_ended(&self) -> bool {
        !matches!(*self.read_end.borrow(), ReadEnd::Open)
    }

    /// 読み取りが失敗していれば、その内容。出力のパイプが閉じただけなら、`None` である。
    pub fn read_error(&self) -> Option<String> {
        match &*self.read_end.borrow() {
            ReadEnd::Failed { message, .. } => Some(message.clone()),
            ReadEnd::Open | ReadEnd::Eof { .. } => None,
        }
    }

    /// 出力を `out` にためながら、`done` が真を返すか、時間が尽きるまで待つ。返り値は `done` の結果。
    ///
    /// 出力のパイプが閉じたら、そこで戻る。
    pub fn pump_until(
        &self,
        out: &mut Vec<u8>,
        timeout: Duration,
        mut done: impl FnMut(&[u8]) -> bool,
    ) -> bool {
        let start = Instant::now();
        loop {
            if done(out) {
                return true;
            }
            let left = timeout.saturating_sub(start.elapsed());
            if left.is_zero() {
                return false;
            }
            match self.recv(left.min(Duration::from_millis(50))) {
                Some(ReaderEvent::Data { bytes, .. }) => out.extend_from_slice(&bytes),
                Some(ReaderEvent::Eof { .. } | ReaderEvent::Failed { .. }) => return done(out),
                None => {}
            }
        }
    }

    /// 終える。子プロセスが終わるのを `exit_timeout` だけ待ち、終わらなければ強制的に終わらせる。
    /// その後、出力を終わりまで読み、疑似コンソールを閉じる。
    pub fn finish(self, exit_timeout: Duration) -> io::Result<Finished> {
        self.finish_with(exit_timeout, Duration::from_secs(10))
    }

    /// [`Session::finish`] と同じ。`clients_timeout` は、子プロセスが終わった後に、残りのクライアントが
    /// 終わって出力が閉じるのを待つ時間である（参照を手放してある場合）。過ぎたら、こちらから閉じる。
    /// こちらから閉じると、残っているクライアントは終了させられる。
    pub fn finish_with(
        mut self,
        exit_timeout: Duration,
        clients_timeout: Duration,
    ) -> io::Result<Finished> {
        let eof_timeout = Duration::from_secs(10);
        // 出力がもう来ないことを、受け取り側が先に受け取っていることがある。その状態は、
        // `self.read_end` に残っている。
        let mut tail = Tail::new(TAIL_MAX_BYTES);
        let mut host_exit_qpc: Option<i64> = None;

        // 子プロセスの終了を待つ。待つ間も、出力は受け取り続ける。受け取らないと、待ち行列が
        // いっぱいになって読むスレッドが止まり、子プロセスの書き込みも止まる。
        //
        // 受け取りは、短い間隔で区切る（`drain_slice`）。出力が途切れずに続いても、区切りごとに、
        // 子プロセスの終了と、待ち時間を確かめる。
        let exit_deadline = Deadline::after(exit_timeout);
        let mut killed = false;
        let exit_code = loop {
            if let Some(code) = self.child.wait(0)? {
                break Some(code);
            }
            if exit_deadline.passed() {
                self.child.kill(1);
                killed = true;
                break self.child.wait(5000)?;
            }
            if self.output_ended() {
                // 出力はもう来ないのに、子プロセスが残っている。少し待つだけにする。
                std::thread::sleep(Duration::from_millis(5));
            } else {
                self.drain_slice(Duration::from_millis(10), exit_deadline, &mut tail);
            }
        };
        let child_exit_qpc = qpc_now();
        // 入力のパイプは、まだ閉じない。端末の側が入力を閉じると、疑似コンソールはその場で終わり、
        // 残っているクライアント（子が起こした孫など）は終了させられる。

        if self.released {
            // 参照は手放してある。最後のクライアントが終われば、パイプは自分から閉じる。
            let deadline = Deadline::after(clients_timeout);
            while !self.output_ended() && !deadline.passed() {
                self.drain_slice(Duration::from_millis(20), deadline, &mut tail);
                self.note_host_exit(&mut host_exit_qpc);
            }
        }
        // 実体のプロセスの CPU 時間は、閉じる前に読む。
        self.note_host_exit(&mut host_exit_qpc);
        let host_cpu = self.host().and_then(|h| h.cpu_times().ok());
        let child_cpu = self.child.cpu_times().ok();

        let mut closed_while_reading = false;
        if !self.output_ended() {
            // 手放せない版か、手放しても閉じなかった。読むスレッドを動かしたまま、別のスレッドで閉じる。
            // 閉じる処理は、出力が読み切られるまで戻らないことがあるので、こちらは受け取り続ける。
            if let Some(pc) = self.pc.take() {
                closed_while_reading = true;
                let closer = std::thread::spawn(move || pc.close());
                let deadline = Deadline::after(eof_timeout);
                while !self.output_ended() && !deadline.passed() {
                    self.drain_slice(Duration::from_millis(20), deadline, &mut tail);
                }
                if matches!(*self.read_end.borrow(), ReadEnd::Eof { .. }) {
                    let _ = closer.join();
                }
                // 「終わり」が来なかったときは、閉じるスレッドを待たない（戻らないかもしれない）。
                // 読み取りが失敗したときも、待たない。
            }
        }
        let child_exit_time = self.child.exit_time();
        let host_exit_time = self.host().and_then(|h| h.exit_time());
        self.input = None;
        if let Some(pc) = self.pc.take() {
            // ここへ来るのは、出力がもう来ないと分かっているときだけである。読むスレッドは、
            // 読み終えているか、失敗して読むのをやめている（読む側の端も閉じている）。
            pc.close();
        }

        let read_end = self.read_end.borrow().clone();
        let close_path = close_path_for(&read_end, self.released, closed_while_reading);
        // 出力のパイプが閉じた時点と、読み取りが失敗した時点は、別々に返す。失敗を、出力の
        // 終わりとして返さない。
        let (eof_qpc, read_failed_qpc, read_error) = match read_end {
            ReadEnd::Open => (None, None, None),
            ReadEnd::Eof { qpc } => (Some(qpc), None, None),
            ReadEnd::Failed { qpc, message } => (None, Some(qpc), Some(message)),
        };
        // 高精度カウンタの値を、時刻に直す。
        let eof_time = eof_qpc.map(|q| {
            let ticks = (q - self.started_qpc).max(0) as u128;
            self.started_time + (ticks * 10_000_000 / qpc_frequency() as u128) as u64
        });
        let mut reader_cpu = None;
        if self.output_ended()
            && let Some(reader) = self.reader.take()
        {
            reader_cpu = reader.join().ok().flatten();
        }
        Ok(Finished {
            exit_code,
            killed,
            tail: std::mem::take(&mut tail.chunks),
            tail_dropped_chunks: tail.dropped_chunks,
            tail_dropped_bytes: tail.dropped_bytes,
            tail_dropped_from_qpc: tail.dropped_from_qpc,
            child_exit_qpc,
            host_exit_qpc,
            eof_qpc,
            close_path,
            read_error,
            read_failed_qpc,
            child_cpu,
            host_cpu,
            child_exit_time,
            host_exit_time,
            eof_time,
            reader_cpu,
        })
    }

    fn note_host_exit(&self, host_exit_qpc: &mut Option<i64>) {
        if host_exit_qpc.is_none()
            && let Some(host) = self.host()
            && let Ok(Some(_)) = host.wait(0)
        {
            *host_exit_qpc = Some(qpc_now());
        }
    }

    /// 出力を受け取って `tail` にためる。最初の 1 つは `wait` だけ待つ。
    ///
    /// 出力が続いていても、[`DRAIN_SLICE`] か `deadline` の早いほうで、いったん戻る。出力の終わりと
    /// 読み取りの失敗は、[`Self::recv`] が `self.read_end` に残す。
    fn drain_slice(&self, wait: Duration, deadline: Deadline, tail: &mut Tail) {
        let until = deadline.slice_end(DRAIN_SLICE);
        drain_events(|wait| self.recv(wait), wait, until, tail);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // `finish` を通らずに捨てられた。子プロセスを終わらせて、疑似コンソールを閉じる。
        // 出力は、もう受け取らない。受け取る側を手放してから閉じる。読むスレッドは、終わりまで
        // 読み捨てる。
        if let Some(pc) = self.pc.take() {
            self.child.kill(1);
            self.input = None;
            close_after_detaching(self.events.take(), || pc.close());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::io::AsRawHandle as _;
    use std::sync::mpsc::channel;

    use windows_sys::Win32::System::IO::CancelSynchronousIo;

    use super::*;

    fn data(qpc: i64, len: usize) -> ReaderEvent {
        ReaderEvent::Data {
            qpc,
            bytes: vec![b'x'; len],
        }
    }

    #[test]
    fn the_tail_keeps_a_prefix_up_to_the_limit_and_counts_the_rest() {
        let mut tail = Tail::new(10);
        tail.push(1, vec![0; 4]);
        tail.push(2, vec![0; 4]);
        // 上限ちょうどまでは、ためる。
        tail.push(3, vec![0; 2]);
        assert_eq!((tail.chunks.len(), tail.bytes), (3, 10));
        assert_eq!((tail.dropped_chunks, tail.dropped_bytes), (0, 0));
        assert_eq!(tail.dropped_from_qpc, None);
        // 上限を超えるものは、ためずに数える。
        tail.push(4, vec![0; 1]);
        assert_eq!((tail.chunks.len(), tail.bytes), (3, 10));
        assert_eq!((tail.dropped_chunks, tail.dropped_bytes), (1, 1));

        // 1 つ捨てた後は、上限に収まる大きさのものも、ためない。途中に穴を作らない。
        let mut tail = Tail::new(10);
        tail.push(1, vec![0; 6]);
        tail.push(2, vec![0; 6]);
        tail.push(3, vec![0; 1]);
        tail.push(4, Vec::new());
        assert_eq!(tail.chunks.iter().map(|c| c.0).collect::<Vec<_>>(), [1]);
        assert_eq!((tail.dropped_chunks, tail.dropped_bytes), (3, 7));
        assert_eq!(tail.dropped_from_qpc, Some(2));
    }

    #[test]
    fn draining_stops_at_the_deadline_even_if_the_output_never_pauses() {
        // いつ受け取っても、すぐに次の出力が届いている相手。待ち行列が空になるのを待つ作りでは、
        // 戻ってこない。
        let mut tail = Tail::new(64);
        let mut calls = 0u64;
        let start = Instant::now();
        let until = start + Duration::from_millis(40);
        drain_events(
            |_| {
                calls += 1;
                Some(data(calls as i64, 16))
            },
            Duration::from_millis(10),
            until,
            &mut tail,
        );
        // 期限を過ぎた所で、戻ってくる。
        assert!(Instant::now() >= until);
        assert!(start.elapsed() < Duration::from_secs(10));
        assert!(calls > 1);
        // 受け取ったぶんは、全部、ためたか数えたかのどちらかである。
        assert_eq!(tail.chunks.len() as u64 + tail.dropped_chunks, calls);
        assert_eq!(tail.chunks.len(), 4);

        // 期限がもう過ぎていても、届いているぶんを 1 つは受け取る。待ちはしない。
        let mut tail = Tail::new(64);
        let mut waits = Vec::new();
        drain_events(
            |wait| {
                waits.push(wait);
                Some(data(1, 1))
            },
            Duration::from_secs(60),
            Instant::now(),
            &mut tail,
        );
        assert_eq!(waits, [Duration::ZERO]);
        assert_eq!(tail.chunks.len(), 1);
    }

    #[test]
    fn draining_returns_when_nothing_arrives_or_the_output_ends() {
        let far = || Instant::now() + Duration::from_secs(60);
        // 何も届かなければ、最初の待ちが切れた所で戻る。待つのは、渡した時間である。
        let mut tail = Tail::new(64);
        let mut waits = Vec::new();
        drain_events(
            |wait| {
                waits.push(wait);
                None
            },
            Duration::from_millis(10),
            far(),
            &mut tail,
        );
        assert_eq!(waits, [Duration::from_millis(10)]);

        // 続けて届いているぶんは、待たずに受け取る。途切れた所で戻る。
        let mut tail = Tail::new(64);
        let mut waits = Vec::new();
        let mut left = 3;
        drain_events(
            |wait| {
                waits.push(wait);
                left -= 1;
                (left >= 0).then(|| data(1, 2))
            },
            Duration::from_millis(10),
            far(),
            &mut tail,
        );
        assert_eq!(
            waits,
            [
                Duration::from_millis(10),
                Duration::ZERO,
                Duration::ZERO,
                Duration::ZERO
            ]
        );
        assert_eq!(tail.chunks.len(), 3);

        // 出力の終わりと、読み取りの失敗では、そこで戻る。
        for last in [
            ReaderEvent::Eof { qpc: 9 },
            ReaderEvent::Failed {
                qpc: 9,
                message: "x".to_string(),
            },
        ] {
            let mut tail = Tail::new(64);
            let mut events = vec![last, data(1, 2)];
            let mut calls = 0;
            drain_events(
                |_| {
                    calls += 1;
                    events.pop()
                },
                Duration::from_millis(10),
                far(),
                &mut tail,
            );
            assert_eq!(calls, 2);
            assert_eq!(tail.chunks.len(), 1);
        }
    }

    #[test]
    fn a_read_failure_is_not_classified_as_the_end_of_the_output() {
        let eof = ReadEnd::Eof { qpc: 1 };
        let failed = ReadEnd::Failed {
            qpc: 1,
            message: "失敗".to_string(),
        };
        // 参照を手放してあり、出力のパイプが自分から閉じた。
        assert_eq!(
            close_path_for(&eof, true, false),
            ClosePath::ReleasedThenEof
        );
        // 読みながら閉じて、出力のパイプが閉じた。
        assert_eq!(
            close_path_for(&eof, true, true),
            ClosePath::ClosedWhileReading
        );
        assert_eq!(
            close_path_for(&eof, false, true),
            ClosePath::ClosedWhileReading
        );
        // 読み取りの失敗は、どの場合も、出力の終わりとは別のものである。
        for (released, closed) in [(true, false), (true, true), (false, true), (false, false)] {
            assert_eq!(
                close_path_for(&failed, released, closed),
                ClosePath::ReadFailed
            );
        }
        // 終わりが届かなかった。
        assert_eq!(
            close_path_for(&ReadEnd::Open, true, true),
            ClosePath::EofTimedOut
        );
    }

    #[test]
    fn the_receiver_is_detached_before_the_console_is_closed() {
        // 読むスレッドの代わり。待ち行列がいっぱいなので、積む所で止まる。
        let (tx, rx) = sync_channel::<u8>(1);
        tx.send(0).unwrap();
        let (freed_tx, freed_rx) = channel();
        let reader = std::thread::spawn(move || {
            let blocked = tx.send(1);
            // 受け取る側が無くなると、積む処理が、誤りで戻る。
            freed_tx.send(blocked.is_err()).unwrap();
        });
        // 止まるのを待つ。
        std::thread::sleep(Duration::from_millis(100));
        assert!(freed_rx.try_recv().is_err());

        let mut closed = false;
        close_after_detaching(Some(rx), || {
            // 閉じる処理が呼ばれた時点で、読むスレッドは、もう止まっていない。受け取る側を
            // 持ったまま閉じる作りでは、ここで待っても、読むスレッドは動かない。
            assert_eq!(freed_rx.recv_timeout(Duration::from_secs(10)), Ok(true));
            closed = true;
        });
        assert!(closed);
        reader.join().unwrap();
    }

    /// 終わらないコンソールのプログラムを、OS 標準の疑似コンソールで始める。
    fn start_idle_shell(queue_chunks: usize) -> Session {
        let backend = Backend::Inbox;
        let env = EnvPlan::inherit();
        let mut options = SessionOptions::new(&backend, "cmd.exe /d /k", &env);
        options.queue_chunks = queue_chunks;
        Session::start(&options).expect("疑似コンソールと cmd.exe を始められる")
    }

    #[test]
    fn a_failed_read_is_reported_as_a_failure_and_not_as_the_end_of_the_output() {
        let session = start_idle_shell(4096);
        let reader = session
            .reader
            .as_ref()
            .expect("読むスレッドがある")
            .as_raw_handle();
        // 読むスレッドが読み取りで待っている所を、取り消す。読み取りは、失敗として戻る。
        // 読み取りの合間に当たると取り消せないので、失敗の出来事が届くまで繰り返す。
        let start = Instant::now();
        let mut failure = None;
        while failure.is_none() && start.elapsed() < Duration::from_secs(20) {
            // SAFETY: 読むスレッドのハンドルは、`session` が持っている間、有効である。
            unsafe { CancelSynchronousIo(reader) };
            match session.recv(Duration::from_millis(20)) {
                Some(ReaderEvent::Failed { qpc, message }) => failure = Some((qpc, message)),
                Some(ReaderEvent::Eof { .. }) => panic!("出力の終わりが届いた"),
                Some(ReaderEvent::Data { .. }) | None => {}
            }
        }
        let (failed_qpc, message) = failure.expect("読み取りの失敗が届く");
        // これ以上は来ない。ただし、出力の終わりではない。
        assert!(session.output_ended());
        assert_eq!(session.read_error(), Some(message.clone()));

        let finished = session
            .finish_with(Duration::from_millis(300), Duration::from_secs(5))
            .expect("終えられる");
        assert_eq!(finished.read_error, Some(message));
        assert_eq!(finished.read_failed_qpc, Some(failed_qpc));
        // 読み取りの失敗を、出力の終わりの時点として返さない。
        assert_eq!(finished.eof_qpc, None);
        assert_eq!(finished.eof_time, None);
        // 参照を手放してあっても、「自分から閉じた」とは判定しない。
        assert_eq!(finished.close_path, ClosePath::ReadFailed);
    }

    #[test]
    fn dropping_a_session_with_a_full_queue_lets_the_reader_finish() {
        // 待ち行列を 1 個にして、出力を受け取らない。読むスレッドは、2 つ目を積む所で止まる。
        let mut session = start_idle_shell(1);
        session
            .write(b"for /l %i in (1,1,200000) do @echo line %i\r\n")
            .expect("入力を書ける");
        std::thread::sleep(Duration::from_millis(500));
        let reader = session.reader.take().expect("読むスレッドがある");
        let start = Instant::now();
        drop(session);
        assert!(start.elapsed() < Duration::from_secs(20));
        // 捨てた後、読むスレッドは、終わりまで読み捨てて、終わる。
        let (done_tx, done_rx) = channel();
        std::thread::spawn(move || {
            let _ = reader.join();
            let _ = done_tx.send(());
        });
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(20)), Ok(()));
    }
}
