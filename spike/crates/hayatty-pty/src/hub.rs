//! 1 本のスレッドで、全部の疑似コンソールを読み書きする。製品のタブが使う。
//!
//! 端末ごとにスレッドを持つ [`Session`](crate::Session) は、記録と計測の道具のために残してある。
//!
//! - 出力は、0 バイトの読み取りを出して届くのを待ち、届いたら共有のバッファで読む。待っている端末は
//!   バッファを持たない。受け取る側がいっぱいなら、次を読まない。表示中の端末を先に読む
//! - 知らせるのを待たせる端末は、その時刻まで読むのも休める。小さな書き込みはパイプにたまり、1 回で読める
//! - 入力は、端末ごとに 1 つずつ重ね合わせで書く。入力を読まないアプリへの大きな貼り付けも、ほかの
//!   端末を止めない。大きさの変更も、待つことになるなら後に回す
//! - 止まり得る処理（起動と [`Action::Ask`]）は、仕事がある間だけ動く補助のスレッドに渡す
//! - 子の終了と短いタイマーは、OS のスレッドプールの待機から完了ポートへ知らせる。高精度タイマーは
//!   APC を受け付けないので、完了ポートの待ちを直接は起こせない
//!
//! 終わり方の手順は [`Session`](crate::Session) と同じで、待つ代わりに期限を持つ。

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_HANDLE_EOF, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED,
    ERROR_PIPE_NOT_CONNECTED, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    ReadFile, SetFileCompletionNotificationModes, WriteFile,
};
use windows_sys::Win32::System::IO::{
    CancelIoEx, CreateIoCompletionPort, GetOverlappedResult, GetQueuedCompletionStatusEx,
    OVERLAPPED, OVERLAPPED_ENTRY, PostQueuedCompletionStatus,
};
use windows_sys::Win32::System::Pipes::PeekNamedPipe;
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, INFINITE,
    RegisterWaitForSingleObject, SetWaitableTimer, TIMER_ALL_ACCESS, UnregisterWaitEx,
    WT_EXECUTEINWAITTHREAD, WT_EXECUTEONLYONCE,
};

use crate::conpty::{Api, PseudoConsole};
use crate::handle::OwnedHandle;
use crate::overlapped::overlapped_pipe;
use crate::process::{Child, SpawnOptions, spawn};
use crate::session::SessionOptions;

/// 1 回の読み取りの上限。
const READ_BYTES: usize = 64 * 1024;
/// 1 回に書く上限。読まれるまで、この大きさのカーネルのメモリーを使う。
const WRITE_BYTES: usize = 64 * 1024;
/// 表示中の端末を続けて読む回数。超えたら、ほかの端末に順番を回す。
const READ_TURNS: usize = 4;
/// 同時に動かす補助のスレッドの上限。
const HELPERS: usize = 3;
/// そのうち、同時に行う起動の上限。つながらないフォルダでの起動は、数十秒止まることがある。残りの
/// 1 本で、動いている端末の [`Action::Ask`] を進める。
const OPENINGS: usize = 2;
/// 子が終わった後、同じコンソールに残ったクライアントを待つ時間。過ぎたら閉じて終わらせる。
/// 出力だけが先に終わったときに、子の終了を待つ時間でもある。
const CLIENTS_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 });
/// 伝えられなかった大きさを、もう一度伝えるまでの時間。
const RESIZE_RETRY: Duration = Duration::from_millis(20);
/// 閉じた後、出力の終わりを待つ時間。
const CLOSE_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 10 });
/// 閉じるためのスレッドを作れなかったときに、もう一度試すまでの時間。
const CLOSE_RETRY: Duration = Duration::from_secs(1);

/// すぐ終わった入出力を、完了ポートへ知らせない。
const FILE_SKIP_COMPLETION_PORT_ON_SUCCESS: u8 = 1;
const FILE_SKIP_SET_EVENT_ON_HANDLE: u8 = 2;

// 完了ポートのキー。端末の番号は 1 から始まり、2 倍が出力、それに 1 を足したものが入力である。
const WAKE: usize = 0;
const TICK: usize = 1;

/// 端末の側の処理。どれも入出力のスレッドで呼ばれるので、待ってはいけない。異常終了したら、その
/// 端末だけを終わらせる。
pub trait Client: Send + 'static {
    /// 子プロセスが始まった。
    fn started(&mut self, pid: u32);

    /// 読めた出力。空にはならない。
    fn output(&mut self, bytes: &[u8]) -> Flow;

    /// 入力の側で次にすること。前の仕事が終わったときと、[`Handle::notify`] の後に呼ばれる。
    /// 書くときは `data` に足して [`Action::Write`] を返す。
    fn next(&mut self, data: &mut Vec<u8>) -> Action;

    /// [`Action::Write`] の分を、これから書く。`unread` は、もう届いていて、まだ
    /// [`Client::output`] に渡していないバイト数。その分は、この入力への返事ではない。
    fn writing(&mut self, _unread: usize) {}

    /// [`Action::Ask`] か [`Handle::answer`] の答え。続けて [`Client::next`] が呼ばれる。
    fn answer(&mut self, yes: bool);

    /// [`Flow::flush`] で頼んだ時刻になった。
    fn flush(&mut self);

    /// 先に読む端末か。表示中の端末だけが真を返す。
    fn urgent(&self) -> bool {
        false
    }

    /// 終わった。`result` は子の終了コードか、始められなかった・読めなかった理由。子がコンソールから
    /// 離れて動き続けていれば、終了コードは無い。
    /// [`Handle::close`] で閉じたときは呼ばれず、後始末が済んだ所で捨てられる。
    fn end(self: Box<Self>, result: io::Result<Option<u32>>);
}

/// 出力を受け取った後の指示。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flow {
    /// いっぱいになった。[`Handle::resume`] まで次を読まない。
    pub pause: bool,
    /// 後で [`Client::flush`] を呼ぶ。`None` なら、前に頼んだ分も取り消す。
    pub flush: Option<Flush>,
}

/// [`Client::flush`] を呼ぶ時刻と、それまでの読み方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Flush {
    /// この時刻に呼ぶ。先に読む端末と、ほかの端末で別々に、早い時刻にまとめる。すでに頼んであれば、
    /// 延ばさない。
    pub at: Instant,
    /// それまで次を読まない。出力はパイプに 64 KiB までたまり、あふれる間は書き手が待つ。
    pub rest: bool,
}

/// 入力の側で次にすること。
#[derive(Default)]
pub enum Action {
    /// 何もない。[`Handle::notify`] か [`Handle::answer`] を待つ。
    #[default]
    Wait,
    /// `data` を書く。書き終えるまで次を尋ねない。
    Write,
    /// 大きさを変える（列、行）。
    Resize(u16, u16),
    /// 補助のスレッドで調べる。答えが出るまで次を尋ねない。
    Ask(Box<dyn FnOnce() -> bool + Send>),
}

/// つないだ 1 組。[`Hub::open`] に渡す処理が作る。
pub struct Connection {
    console: PseudoConsole,
    child: Child,
    input: OwnedHandle,
    output: OwnedHandle,
}

impl Connection {
    /// 疑似コンソールを作り、子プロセスを始める。止まることがあるので、補助のスレッドで呼ぶ。
    pub fn open(options: &SessionOptions<'_>) -> io::Result<Self> {
        let (input, console_input) = overlapped_pipe(false, 4096)?;
        let (output, console_output) = overlapped_pipe(true, READ_BYTES as u32)?;
        let mut console = PseudoConsole::create_on(
            options.backend,
            options.cols,
            options.rows,
            options.flags,
            (console_input, console_output),
            false,
        )?;
        let spawned = spawn(
            &console,
            &SpawnOptions {
                command_line: options.command_line,
                cwd: options.cwd,
                env: options.env,
                priority_class: options.priority_class,
            },
        );
        let child = match spawned {
            Ok(child) => child,
            Err(err) => {
                // 読む端を先に閉じる。古い Windows の閉じる処理は、出力の行き先があると戻らない。
                drop(output);
                console.close();
                return Err(err);
            }
        };
        console.close_pty_ends();
        if !options.never_release {
            let _ = console.release();
        }
        Ok(Self {
            console,
            child,
            input,
            output,
        })
    }

    /// 大きさを変えると、見えている行だけを折り返し直して、画面の全部を送り直してくるか。同梱版は
    /// 送り直さず、必要になったときにカーソルの位置だけを尋ねる。
    pub fn reflows(&self) -> bool {
        self.console.library().is_none()
    }
}

type Opening = Box<dyn FnOnce() -> io::Result<Connection> + Send>;

enum Message {
    Open(Box<dyn Client>, Opening),
    Opened(Box<io::Result<Connection>>),
    Notify,
    Resume,
    Flush,
    Answer(bool),
    Exited,
    /// 別のスレッドで疑似コンソールを閉じ終えた。
    Closed,
    Close,
    Stop,
}

#[derive(Default)]
struct Inbox {
    messages: Vec<(usize, Message)>,
    woken: bool,
}

type Job = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Helpers {
    openings: VecDeque<Job>,
    questions: VecDeque<Job>,
    running: usize,
    /// 起動をしているスレッドの数。
    opening: usize,
}

impl Helpers {
    /// 次の仕事と、それが起動かどうか。
    fn next(&mut self) -> Option<(Job, bool)> {
        if let Some(job) = self.questions.pop_front() {
            return Some((job, false));
        }
        if self.opening == OPENINGS {
            return None;
        }
        self.openings.pop_front().map(|job| (job, true))
    }
}

struct Shared {
    port: OwnedHandle,
    inbox: Mutex<Inbox>,
    helpers: Mutex<Helpers>,
    /// 後始末の済んでいない端末の数。
    active: Mutex<usize>,
    idle: Condvar,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn wake(&self, key: usize) -> bool {
        // SAFETY: ポートは自分が持っている。重ね合わせの構造体を伴わない通知である。
        unsafe { PostQueuedCompletionStatus(self.port.as_raw(), 0, key, null()) != 0 }
    }

    fn post(&self, id: usize, message: Message) {
        let mut inbox = lock(&self.inbox);
        inbox.messages.push((id, message));
        // 知らせるのに失敗したら、次に積むときにもう一度試す。
        if !inbox.woken {
            inbox.woken = self.wake(WAKE);
        }
    }

    fn take(&self, messages: &mut Vec<(usize, Message)>) {
        let mut inbox = lock(&self.inbox);
        inbox.woken = false;
        std::mem::swap(&mut inbox.messages, messages);
    }

    /// 補助のスレッドで `job` を動かす。スレッドは、仕事が無くなったら終わる。
    ///
    /// 誤りを返したら、`job` は動かない。
    fn help(self: &Arc<Self>, job: Job, opening: bool) -> io::Result<()> {
        let mut helpers = lock(&self.helpers);
        if opening {
            helpers.openings.push_back(job);
        } else {
            helpers.questions.push_back(job);
        }
        if helpers.running == HELPERS {
            return Ok(());
        }
        helpers.running += 1;
        let shared = self.clone();
        let spawned = thread::Builder::new()
            .name("pty-helper".into())
            .spawn(move || shared.work());
        let Err(err) = spawned else {
            return Ok(());
        };
        helpers.running -= 1;
        if helpers.running != 0 {
            // 動いているスレッドが、いまの仕事の後で引き受ける。
            return Ok(());
        }
        if opening {
            helpers.openings.pop_back();
        } else {
            helpers.questions.pop_back();
        }
        Err(err)
    }

    fn work(&self) {
        let mut opened = false;
        loop {
            let mut helpers = lock(&self.helpers);
            helpers.opening -= usize::from(opened);
            let Some((job, opening)) = helpers.next() else {
                helpers.running -= 1;
                return;
            };
            helpers.opening += usize::from(opening);
            opened = opening;
            drop(helpers);
            job();
        }
    }
}

/// 1 つの端末への合図。どのスレッドからでも呼べて、待たない。
#[derive(Clone)]
pub struct Handle {
    shared: Arc<Shared>,
    id: usize,
}

impl Handle {
    /// 入力を積んだ。
    pub fn notify(&self) {
        self.shared.post(self.id, Message::Notify);
    }

    /// 受け取る側に空きができた。
    pub fn resume(&self) {
        self.shared.post(self.id, Message::Resume);
    }

    /// 頼んである [`Client::flush`] を、時刻を待たずに呼ぶ。表示中の端末になったときに使う。
    pub fn flush(&self) {
        self.shared.post(self.id, Message::Flush);
    }

    /// 利用者の返事など、補助のスレッドの外で決まった答えを渡す。
    pub fn answer(&self, yes: bool) {
        self.shared.post(self.id, Message::Answer(yes));
    }

    /// 閉じる。子プロセスを終わらせ、残りの出力は捨てる。
    pub fn close(&self) {
        self.shared.post(self.id, Message::Close);
    }
}

/// 入出力のスレッドの持ち主。捨てると、全部の端末を閉じ、スレッドの終わりを待つ。
pub struct Hub {
    shared: Arc<Shared>,
    next: Mutex<usize>,
    thread: Option<JoinHandle<()>>,
}

impl Hub {
    pub fn new() -> io::Result<Self> {
        // SAFETY: 新しいポートを作る形である。
        let port = unsafe {
            OwnedHandle::from_raw(CreateIoCompletionPort(
                INVALID_HANDLE_VALUE,
                null_mut(),
                0,
                1,
            ))
        };
        let shared = Arc::new(Shared {
            port: port.ok_or_else(io::Error::last_os_error)?,
            inbox: Mutex::default(),
            helpers: Mutex::default(),
            active: Mutex::default(),
            idle: Condvar::new(),
        });
        // SAFETY: 名前の無い手動リセットのイベントである。
        let event = unsafe { OwnedHandle::from_raw(CreateEventW(null(), 1, 0, null())) }
            .ok_or_else(io::Error::last_os_error)?;
        let state = shared.clone();
        let thread = thread::Builder::new()
            .name("pty-io".into())
            .spawn(move || Worker::new(state, event).run())?;
        Ok(Self {
            shared,
            next: Mutex::new(1),
            thread: Some(thread),
        })
    }

    /// 補助のスレッドで `open` を動かし、できた 1 組の読み書きを始める。
    pub fn open(
        &self,
        client: impl FnOnce(Handle) -> Box<dyn Client>,
        open: impl FnOnce() -> io::Result<Connection> + Send + 'static,
    ) -> Handle {
        let mut next = lock(&self.next);
        let id = *next;
        *next += 1;
        drop(next);
        let handle = Handle {
            shared: self.shared.clone(),
            id,
        };
        *lock(&self.shared.active) += 1;
        self.shared
            .post(id, Message::Open(client(handle.clone()), Box::new(open)));
        handle
    }

    /// 全部の端末の後始末が済むのを待つ。返り値は、時間のうちに済んだか。
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let active = lock(&self.shared.active);
        let (active, _) = self
            .shared
            .idle
            .wait_timeout_while(active, timeout, |n| *n != 0)
            .unwrap_or_else(PoisonError::into_inner);
        *active == 0
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.shared.post(0, Message::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Watch {
    shared: Arc<Shared>,
    /// 子の終了を待つ端末。`None` はタイマー。
    id: Option<usize>,
}

/// OS のスレッドプールに頼んだ待機。
struct Waiter {
    wait: HANDLE,
    watch: *mut Watch,
}

unsafe extern "system" fn signaled(watch: *mut c_void, _: u8) {
    // SAFETY: `Waiter` は、呼び出しが全部終わるまで待ってから `Watch` を捨てる。
    let watch = unsafe { &*watch.cast::<Watch>() };
    match watch.id {
        Some(id) => watch.shared.post(id, Message::Exited),
        None => {
            watch.shared.wake(TICK);
        }
    }
}

impl Waiter {
    /// `object` は、返り値を捨てるまで閉じないこと。
    fn new(shared: &Arc<Shared>, object: &OwnedHandle, id: Option<usize>) -> io::Result<Self> {
        let watch = Box::into_raw(Box::new(Watch {
            shared: shared.clone(),
            id,
        }));
        let once = if id.is_some() { WT_EXECUTEONLYONCE } else { 0 };
        let mut wait = null_mut();
        // SAFETY: `watch` は、解除を待ち終えるまで有効である。処理は積むだけなので、待機用の
        // スレッドで直接動かしてよい。
        let ok = unsafe {
            RegisterWaitForSingleObject(
                &mut wait,
                object.as_raw(),
                Some(signaled),
                watch.cast(),
                INFINITE,
                WT_EXECUTEINWAITTHREAD | once,
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            // SAFETY: 登録されなかったので、ほかに使う所は無い。
            drop(unsafe { Box::from_raw(watch) });
            return Err(err);
        }
        Ok(Self { wait, watch })
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        // SAFETY: 解除は、動いている呼び出しが終わるまで戻らない。その後は誰も `watch` を使わない。
        unsafe {
            UnregisterWaitEx(self.wait, INVALID_HANDLE_VALUE);
            drop(Box::from_raw(self.watch));
        }
    }
}

struct Timer {
    // 待機を先に解除してから、タイマーを閉じる。
    _waiter: Waiter,
    handle: OwnedHandle,
    /// 次に鳴る時刻。
    due: Option<Instant>,
}

impl Timer {
    fn new(shared: &Arc<Shared>) -> Option<Self> {
        // SAFETY: 名前の無い自動リセットのタイマーである。
        let handle = unsafe {
            OwnedHandle::from_raw(CreateWaitableTimerExW(
                null(),
                null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            ))
        }?;
        Some(Self {
            _waiter: Waiter::new(shared, &handle, None).ok()?,
            handle,
            due: None,
        })
    }

    /// `at` に知らせる。もっと早く鳴るなら、そのときに合わせ直す。
    fn arm(&mut self, at: Instant) -> bool {
        if self.due.is_some_and(|due| due <= at) {
            return true;
        }
        let left = at.saturating_duration_since(Instant::now());
        let due = -(left.as_nanos().div_ceil(100).max(1) as i64);
        // SAFETY: 相対時刻の 1 回だけのタイマーで、呼び戻す処理は渡さない。
        let ok = unsafe { SetWaitableTimer(self.handle.as_raw(), &due, 0, None, null(), 0) } != 0;
        self.due = ok.then_some(at);
        ok
    }
}

/// [`Client::flush`] を呼ぶ時刻。タイマーは 1 つだけ使い、早いほうに合わせる。
struct Alarm {
    timer: Option<Timer>,
    /// 先に読む端末と、ほかの端末の時刻。1 つにまとめると、表示中の端末へ短い間隔で知らせるたびに、
    /// ほかの端末も起きる。
    due: [Option<Instant>; 2],
}

impl Alarm {
    /// `group` の端末を `at` に知らせる。もっと早い時刻があれば、そちらにまとめる。タイマーを
    /// 使えなければ偽。
    fn set(&mut self, group: usize, at: Instant) -> bool {
        let at = self.due[group].map_or(at, |due| due.min(at));
        let armed = self.timer.as_mut().is_some_and(|timer| timer.arm(at));
        if armed {
            self.due[group] = Some(at);
        }
        armed
    }

    fn next(&self) -> Option<Instant> {
        self.due.into_iter().flatten().min()
    }

    /// タイマーが鳴った。
    fn rang(&mut self) {
        if let Some(timer) = &mut self.timer {
            timer.due = None;
        }
    }

    /// 時刻になった組を取り出し、残りにタイマーを合わせ直す。
    fn take_due(&mut self) -> [bool; 2] {
        if self.next().is_none() {
            return [false; 2];
        }
        let now = Instant::now();
        let due = self
            .due
            .each_mut()
            .map(|due| due.take_if(|at| *at <= now).is_some());
        if due.contains(&true) {
            // 鳴ったことがまだ届いていなくても、次に鳴らせるようにする。
            self.rang();
        }
        if let (Some(at), Some(timer)) = (self.next(), &mut self.timer) {
            // 合わせられなければ、完了ポートの時間切れで気付く。
            timer.arm(at);
        }
        due
    }
}

/// [`Client::flush`] を頼まれてから、呼ぶまでの段階。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flushing {
    /// [`Alarm::due`] のこの組の時刻を待っている。
    At(usize),
    /// 時刻になった。[`Worker::due`] の順番が来たら読み、知らせる。
    Now,
}

struct Slot {
    id: usize,
    shared: Arc<Shared>,
    client: Box<dyn Client>,
    opening: bool,
    // 終了の待機を解除してから、プロセスのハンドルを閉じる。
    exit: Option<Waiter>,
    child: Option<Child>,
    console: Option<PseudoConsole>,
    output: Option<OwnedHandle>,
    input: Option<OwnedHandle>,
    /// 出したままの読み取りと書き込み。OS が使い終えるまで、動かしも捨てもしない。
    read: Box<OVERLAPPED>,
    write: Box<OVERLAPPED>,
    data: Vec<u8>,
    sent: usize,
    /// まだ伝えていない大きさと、もう一度伝える時刻。
    size: Option<(u16, u16, Instant)>,
    /// 読む順番を待っている。
    queued: bool,
    /// 次の出力が届いている。
    ready: bool,
    reading: bool,
    writing: bool,
    paused: bool,
    /// 知らせるまで、次を読まずに休んでいる。[`Slot::flushing`] の間だけ立つ。
    resting: bool,
    asking: bool,
    flushing: Option<Flushing>,
    /// 子が終わったか、続けられなくなった。
    ended: bool,
    code: Option<u32>,
    failure: Option<io::Error>,
    /// 閉じている途中。出力を受け取る相手はいない。
    closing: bool,
    /// 別のスレッドが疑似コンソールを閉じている。
    detached: bool,
    /// 終わりが届かないので、待つのをやめた。
    abandoned: bool,
    deadline: Option<Instant>,
}

enum Received {
    Pending,
    Data(usize),
    End(Option<io::Error>),
}

fn ended(code: u32) -> Option<io::Error> {
    match code {
        ERROR_BROKEN_PIPE | ERROR_HANDLE_EOF | ERROR_PIPE_NOT_CONNECTED => None,
        // こちらで取り消した読み取り。
        ERROR_OPERATION_ABORTED => None,
        _ => Some(io::Error::from_raw_os_error(code as i32)),
    }
}

impl Slot {
    fn new(id: usize, shared: &Arc<Shared>, client: Box<dyn Client>) -> Self {
        Self {
            id,
            shared: shared.clone(),
            client,
            opening: true,
            exit: None,
            child: None,
            console: None,
            output: None,
            input: None,
            read: Box::default(),
            write: Box::default(),
            data: Vec::new(),
            sent: 0,
            size: None,
            queued: false,
            ready: false,
            reading: false,
            writing: false,
            paused: false,
            resting: false,
            asking: false,
            flushing: None,
            ended: false,
            code: None,
            failure: None,
            closing: false,
            detached: false,
            abandoned: false,
            deadline: None,
        }
    }

    /// 端末の側の処理を呼ぶ。
    fn call<T: Default>(&mut self, job: impl FnOnce(&mut dyn Client) -> T) -> T {
        catch_unwind(AssertUnwindSafe(|| job(&mut *self.client))).unwrap_or_else(|_| {
            self.fail(io::Error::other(crate::PtyError::TerminalPanicked));
            T::default()
        })
    }

    /// 出力を受け取る相手がいるか。
    fn listening(&self) -> bool {
        !self.closing && self.failure.is_none()
    }

    /// もう届いているのに、まだ読んでいない出力のバイト数。
    fn unread(&self) -> usize {
        let mut bytes = 0;
        if let Some(output) = &self.output {
            // SAFETY: 開いている読み取り側から、たまっている量だけを受け取る。中身は取り出さない。
            // 失敗したら 0 のままになる。
            unsafe {
                PeekNamedPipe(
                    output.as_raw(),
                    null_mut(),
                    0,
                    null_mut(),
                    &mut bytes,
                    null_mut(),
                )
            };
        }
        bytes as usize
    }

    /// 頼まれていれば、いま知らせる。
    fn flush(&mut self) {
        if self.flushing.take().is_some() && self.listening() {
            self.call(|client| client.flush());
        }
    }

    /// 次の出力を待つ。もう届いていれば `None`。
    fn wait_for_output(&mut self, buffer: &mut [u8]) -> Option<Received> {
        let output = self.output.as_ref()?;
        *self.read = OVERLAPPED::default();
        // SAFETY: 長さ 0 なので、バッファには書かれない。`read` は箱に入っていて動かず、
        // `reading` の間は捨てない。
        unsafe {
            if ReadFile(
                output.as_raw(),
                buffer.as_mut_ptr(),
                0,
                null_mut(),
                &mut *self.read,
            ) != 0
            {
                return None;
            }
            Some(match GetLastError() {
                ERROR_IO_PENDING => {
                    self.reading = true;
                    Received::Pending
                }
                code => Received::End(ended(code)),
            })
        }
    }

    /// 届いている出力を読む。
    fn receive(&mut self, buffer: &mut [u8], event: &OwnedHandle) -> Received {
        let Some(output) = &self.output else {
            return Received::End(None);
        };
        // イベントの最下位ビットを立てると、完了ポートには知らされない。
        let mut now = OVERLAPPED {
            hEvent: (event.as_raw() as usize | 1) as HANDLE,
            ..Default::default()
        };
        let mut n = 0;
        // SAFETY: `now` と `buffer` を OS が使うのは、この呼び出しの間だけである。待ちになったら
        // 取り消し、終わったことを確かめてから戻る。
        unsafe {
            let handle = output.as_raw();
            if ReadFile(
                handle,
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                &mut n,
                &mut now,
            ) != 0
            {
                return Received::Data(n as usize);
            }
            let code = GetLastError();
            if code != ERROR_IO_PENDING {
                return Received::End(ended(code));
            }
            // 長さ 0 で書かれたときだけ、ここへ来る。
            CancelIoEx(handle, &now);
            if GetOverlappedResult(handle, &now, &mut n, 1) != 0 {
                return Received::Data(n as usize);
            }
            match GetLastError() {
                ERROR_OPERATION_ABORTED => Received::Data(0),
                code => Received::End(ended(code)),
            }
        }
    }

    /// `data` の残りを書く。書き終えたか、もう書けなければ真。
    fn send(&mut self) -> bool {
        while let Some(input) = &self.input
            && self.sent < self.data.len()
        {
            let rest = &self.data[self.sent..];
            let mut n = 0;
            *self.write = OVERLAPPED::default();
            // SAFETY: `writing` の間は、`data` にも `write` にも触れず、捨てない。
            let ok = unsafe {
                WriteFile(
                    input.as_raw(),
                    rest.as_ptr(),
                    rest.len().min(WRITE_BYTES) as u32,
                    &mut n,
                    &mut *self.write,
                )
            };
            if ok != 0 && n != 0 {
                self.sent += n as usize;
                continue;
            }
            // SAFETY: 直前の失敗の理由を読むだけである。
            if ok == 0 && unsafe { GetLastError() } == ERROR_IO_PENDING {
                self.writing = true;
                return false;
            }
            // 相手が閉じている。子の終了か、出力の終わりが続けて届く。
            self.input = None;
        }
        self.sent = 0;
        self.data.clear();
        self.data.shrink_to(4096);
        true
    }

    /// まだ伝えていない大きさを伝える。
    fn resize(&mut self) {
        if let Some((cols, rows, _)) = self.size.take()
            && let Some(console) = &self.console
            // 閉じかけの疑似コンソールなら失敗する。終わりは別に届く。
            && matches!(console.try_resize(cols, rows), Ok(false))
        {
            self.size = Some((cols, rows, Instant::now() + RESIZE_RETRY));
        }
    }

    /// 疑似コンソールを閉じる。出力は、終わりまで読み続ける。
    fn close_console(&mut self) {
        self.deadline = Some(Instant::now() + CLOSE_TIMEOUT);
        let Some(console) = self.console.take() else {
            return;
        };
        if console.released() {
            // 参照を手放せる版では、閉じる処理も待たずに戻る。
            console.close();
            return;
        }
        // 手放せない版では、出力が読み切られるまで戻らない。ほかの端末を止めないよう、別のスレッドで閉じる。
        let shelf = Arc::new(Mutex::new(Some(console)));
        let (taken, done, id) = (shelf.clone(), self.shared.clone(), self.id);
        let spawned = thread::Builder::new()
            .name("pty-close".into())
            .spawn(move || {
                let console = lock(&taken).take();
                drop(console);
                done.post(id, Message::Closed);
            });
        self.detached = spawned.is_ok();
        if !self.detached {
            // ここで閉じると、出力を読む自分が待つことになる。後でもう一度試す。
            self.console = lock(&shelf).take();
            self.deadline = Some(Instant::now() + CLOSE_RETRY);
        }
    }

    /// 子プロセスを終わらせ、入力を止めて、疑似コンソールを閉じ始める。
    fn shut(&mut self) {
        self.exit = None;
        if let Some(child) = &self.child {
            child.kill(1);
        }
        if !self.writing {
            self.input = None;
        } else if let Some(input) = &self.input {
            // SAFETY: 出したままの書き込みを取り消す。終わったことは完了ポートに届く。
            unsafe { CancelIoEx(input.as_raw(), &*self.write) };
        }
        self.close_console();
    }

    /// 続けられない失敗。終わりとして `err` を知らせる。
    fn fail(&mut self, err: io::Error) {
        self.failure.get_or_insert(err);
        if !self.ended && !self.closing {
            self.ended = true;
            self.shut();
        }
    }

    fn finished(&self) -> bool {
        (self.closing || self.ended)
            && !(self.opening || self.reading || self.writing || self.detached)
            && self.output.is_none()
    }
}

struct Worker {
    shared: Arc<Shared>,
    slots: HashMap<usize, Slot>,
    /// 出力が届いている端末。
    turns: VecDeque<usize>,
    alarm: Alarm,
    /// 知らせる時刻になった端末と、そのうち読み終えたもの。同じ端末は、知らせるまで入れ直さない。
    due: VecDeque<usize>,
    due_read: Vec<usize>,
    buffer: Vec<u8>,
    event: OwnedHandle,
    /// 一度使った `conpty.dll`。解放は、ほかのスレッドが DLL を読み込み終えるまで戻らないことが
    /// あるので、最後の端末を閉じるときに解放しないように持っておく。
    library: Option<Arc<Api>>,
    stopping: bool,
}

impl Worker {
    fn new(shared: Arc<Shared>, event: OwnedHandle) -> Self {
        Self {
            alarm: Alarm {
                timer: Timer::new(&shared),
                due: [None; 2],
            },
            shared,
            slots: HashMap::new(),
            turns: VecDeque::new(),
            due: VecDeque::new(),
            due_read: Vec::new(),
            buffer: vec![0; READ_BYTES],
            event,
            library: None,
            stopping: false,
        }
    }

    fn run(mut self) {
        let mut entries = [OVERLAPPED_ENTRY::default(); 64];
        let mut messages = Vec::new();
        while !self.stopping || !self.slots.is_empty() {
            let timeout = if self.turns.is_empty() && self.due.is_empty() {
                self.timeout()
            } else {
                0
            };
            let mut count = 0;
            // SAFETY: 配列の長さまで書き込む。
            let arrived = unsafe {
                GetQueuedCompletionStatusEx(
                    self.shared.port.as_raw(),
                    entries.as_mut_ptr(),
                    entries.len() as u32,
                    &mut count,
                    timeout,
                    0,
                )
            } != 0;
            // 時間切れのときの件数は、決められていない。前の回の中身を読まないようにする。
            let entries = &entries[..if arrived { count as usize } else { 0 }];
            // 打鍵を、届いている出力より先に書く。
            self.shared.take(&mut messages);
            for (id, message) in messages.drain(..) {
                self.handle(id, message);
            }
            for entry in entries {
                match entry.lpCompletionKey {
                    WAKE => {}
                    TICK => self.alarm.rang(),
                    key if key % 2 == 0 => self.read_done(key / 2),
                    key => self.write_done(key / 2),
                }
            }
            self.read_next();
            self.flush_due();
            self.expire();
        }
    }

    fn timeout(&self) -> u32 {
        let retry = |slot: &Slot| slot.size.map(|(_, _, at)| at);
        // 知らせる時刻も含める。タイマーが鳴ったことが届かなければ、休んでいる端末を読む者がいなくなる。
        let next = self
            .slots
            .values()
            .flat_map(|slot| slot.deadline.into_iter().chain(retry(slot)))
            .chain(self.alarm.next())
            .min();
        next.map_or(INFINITE, |at| {
            let left = at.saturating_duration_since(Instant::now());
            left.as_millis().min(60_000) as u32 + 1
        })
    }

    fn handle(&mut self, id: usize, message: Message) {
        match message {
            Message::Open(client, open) => {
                let mut slot = Slot::new(id, &self.shared, client);
                slot.closing = self.stopping;
                self.slots.insert(id, slot);
                let shared = self.shared.clone();
                let job = Box::new(move || {
                    let result = catch_unwind(AssertUnwindSafe(open)).unwrap_or_else(|_| {
                        Err(io::Error::other(crate::PtyError::StartupPanicked))
                    });
                    shared.post(id, Message::Opened(Box::new(result)));
                });
                if let Err(err) = self.shared.help(job, true) {
                    self.opened(id, Err(err));
                }
            }
            Message::Opened(result) => self.opened(id, *result),
            Message::Notify => self.pump(id),
            Message::Resume => {
                if let Some(slot) = self.slots.get_mut(&id) {
                    slot.paused = false;
                    slot.resting = false;
                    self.enqueue(id);
                }
            }
            Message::Flush => self.flush(id),
            Message::Answer(yes) => {
                if let Some(slot) = self.slots.get_mut(&id)
                    && slot.listening()
                {
                    slot.asking = false;
                    slot.call(|client| client.answer(yes));
                    self.pump(id);
                }
            }
            Message::Exited => self.exited(id),
            Message::Closed => {
                if let Some(slot) = self.slots.get_mut(&id) {
                    slot.detached = false;
                    self.settle(id);
                }
            }
            Message::Close => self.close(id),
            Message::Stop => {
                self.stopping = true;
                for id in self.slots.keys().copied().collect::<Vec<_>>() {
                    self.close(id);
                }
            }
        }
    }

    fn close(&mut self, id: usize) {
        if let Some(slot) = self.slots.get_mut(&id)
            && !slot.closing
        {
            slot.closing = true;
            slot.paused = false;
            slot.resting = false;
            // 起動している途中なら、できた後で閉じる。
            if !slot.opening {
                slot.shut();
                self.enqueue(id);
                self.settle(id);
            }
        }
    }

    fn opened(&mut self, id: usize, result: io::Result<Connection>) {
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        slot.opening = false;
        let connection = match result {
            Ok(connection) => connection,
            Err(err) => {
                slot.failure = Some(err);
                slot.ended = true;
                return self.settle(id);
            }
        };
        let port = self.shared.port.as_raw();
        let attach = |handle: &OwnedHandle, key| {
            // SAFETY: どちらも、いま作った自分のハンドルである。
            unsafe {
                if CreateIoCompletionPort(handle.as_raw(), port, key, 0).is_null()
                    || SetFileCompletionNotificationModes(
                        handle.as_raw(),
                        FILE_SKIP_COMPLETION_PORT_ON_SUCCESS | FILE_SKIP_SET_EVENT_ON_HANDLE,
                    ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        };
        let ready = attach(&connection.output, 2 * id)
            .and_then(|()| attach(&connection.input, 2 * id + 1))
            .and_then(|()| Waiter::new(&self.shared, connection.child.handle(), Some(id)));
        let pid = connection.child.pid();
        if self.library.is_none() {
            self.library = connection.console.library();
        }
        slot.console = Some(connection.console);
        slot.child = Some(connection.child);
        slot.output = Some(connection.output);
        slot.input = Some(connection.input);
        match ready {
            // 起動している間に閉じられた。
            _ if slot.closing => slot.shut(),
            Ok(exit) => {
                slot.exit = Some(exit);
                slot.call(|client| client.started(pid));
            }
            Err(err) => slot.fail(err),
        }
        self.enqueue(id);
        self.pump(id);
    }

    /// 読む順番に並べる。
    fn enqueue(&mut self, id: usize) {
        if let Some(slot) = self.slots.get_mut(&id)
            && !std::mem::replace(&mut slot.queued, true)
        {
            self.turns.push_back(id);
        }
    }

    /// 休むのをやめて、読む順番に並べる。
    fn rouse(&mut self, id: usize) {
        if let Some(slot) = self.slots.get_mut(&id)
            && std::mem::take(&mut slot.resting)
        {
            self.enqueue(id);
        }
    }

    /// 表示中の端末を先に読む。ほかの端末は 1 回だけ読み、打鍵が届いていないかを見に戻る。
    fn read_next(&mut self) {
        let urgent = |id: &usize| self.slots.get(id).is_some_and(|s| s.client.urgent());
        if let Some(at) = self.turns.iter().position(urgent)
            && let Some(id) = self.turns.remove(at)
        {
            self.read(id, READ_TURNS);
        }
        if let Some(id) = self.turns.pop_front() {
            self.read(id, 1);
        }
    }

    /// 届いている出力を `times` 回まで読み、受け取る側に渡す。続きがあれば、もう一度並べる。
    fn read(&mut self, id: usize, times: usize) {
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        slot.queued = false;
        let mut left = times;
        loop {
            if slot.abandoned && !slot.reading {
                slot.output = None;
                return self.settle(id);
            }
            if slot.reading || slot.paused || slot.resting || slot.output.is_none() {
                return;
            }
            if !slot.ready {
                match slot.wait_for_output(&mut self.buffer) {
                    None => slot.ready = true,
                    Some(Received::End(err)) => return self.read_ended(id, err),
                    Some(_) => return,
                }
            }
            if left == 0 {
                break;
            }
            left -= 1;
            slot.ready = false;
            match slot.receive(&mut self.buffer, &self.event) {
                Received::End(err) => return self.read_ended(id, err),
                Received::Data(n) if n != 0 && slot.listening() => {
                    let bytes = &self.buffer[..n];
                    let flow = slot.call(|client| client.output(bytes));
                    slot.paused = flow.pause;
                    slot.resize();
                    let group = usize::from(!slot.client.urgent());
                    match flow.flush {
                        None => slot.flushing = None,
                        // 頼まれるまでもなく、この後すぐに知らせる。
                        Some(_) if slot.flushing == Some(Flushing::Now) => {}
                        Some(Flush { at, rest }) if self.alarm.set(group, at) => {
                            slot.flushing = Some(Flushing::At(group));
                            // 終わりかけの端末と、大きさの変更を伝えられずにいる端末は、休まずに読む。
                            slot.resting = rest && !slot.ended && slot.size.is_none();
                        }
                        // タイマーを使えなければ、まとめずに渡す。
                        Some(_) => {
                            slot.flushing = None;
                            slot.call(|client| client.flush());
                        }
                    }
                }
                _ => {}
            }
        }
        self.enqueue(id);
    }

    fn read_ended(&mut self, id: usize, err: Option<io::Error>) {
        if let Some(slot) = self.slots.get_mut(&id) {
            slot.output = None;
            // 子の終了が届くまで間が空くことがある。それまでの出力は、先に知らせる。
            slot.flush();
            if let Some(err) = err {
                slot.fail(err);
            } else if !slot.ended && !slot.closing {
                // ふつうは、子の終了がすぐ後に届く。
                slot.deadline = Some(Instant::now() + CLIENTS_TIMEOUT);
            }
            self.settle(id);
        }
    }

    fn read_done(&mut self, id: usize) {
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        slot.reading = false;
        let Some(output) = &slot.output else {
            return self.settle(id);
        };
        let mut n = 0;
        // SAFETY: 終わったことが届いた読み取りの結果を読む。
        if unsafe { GetOverlappedResult(output.as_raw(), &*slot.read, &mut n, 0) } != 0 {
            slot.ready = true;
            return self.enqueue(id);
        }
        // SAFETY: 直前の失敗の理由を読むだけである。
        let err = ended(unsafe { GetLastError() });
        self.read_ended(id, err);
    }

    fn write_done(&mut self, id: usize) {
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        slot.writing = false;
        let mut n = 0;
        // SAFETY: 終わったことが届いた書き込みの結果を読む。
        let ok = slot.input.as_ref().is_some_and(|input| unsafe {
            GetOverlappedResult(input.as_raw(), &*slot.write, &mut n, 0) != 0
        });
        if !ok || slot.closing {
            slot.input = None;
        }
        slot.sent += n as usize;
        if !slot.closing && slot.send() {
            self.pump(id);
        }
        // 出力の終わりが先に届き、この完了だけを待っていたことがある。
        self.settle(id);
    }

    /// 入力の側を、待つことになるまで進める。
    fn pump(&mut self, id: usize) {
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        let mut stirred = false;
        while !(slot.opening || slot.closing || slot.writing || slot.asking || slot.ended) {
            let mut data = std::mem::take(&mut slot.data);
            let action = slot.call(|client| client.next(&mut data));
            slot.data = data;
            stirred |= matches!(action, Action::Write | Action::Resize(..));
            match action {
                Action::Wait => break,
                Action::Write => {
                    // すぐに届く返事を数に入れないように、書く前に調べる。
                    let unread = slot.unread();
                    slot.call(|client| client.writing(unread));
                    slot.send();
                }
                Action::Resize(cols, rows) => {
                    slot.size = Some((cols, rows, Instant::now()));
                    slot.resize();
                }
                Action::Ask(question) => {
                    slot.asking = true;
                    let shared = self.shared.clone();
                    let job = Box::new(move || {
                        let yes = catch_unwind(AssertUnwindSafe(question)).unwrap_or(false);
                        shared.post(id, Message::Answer(yes));
                    });
                    if self.shared.help(job, false).is_err() {
                        self.shared.post(id, Message::Answer(false));
                    }
                }
            }
        }
        // 入力には返事が来る。大きさの変更は、出力を読むまで読まれないことがある。異常終了したら、
        // 出力の終わりまで読む。
        if stirred || slot.ended {
            self.rouse(id);
        }
    }

    fn exited(&mut self, id: usize) {
        let Some(slot) = self.slots.get_mut(&id) else {
            return;
        };
        if slot.closing || slot.ended {
            return;
        }
        slot.exit = None;
        slot.ended = true;
        slot.code = slot.child.as_ref().and_then(|c| c.wait(0).ok().flatten());
        // 入力のパイプは、まだ閉じない。閉じると、残っているクライアントが終了させられる。
        if slot.console.as_ref().is_some_and(PseudoConsole::released) {
            // 最後のクライアントが終われば、出力のパイプは自分から閉じる。
            slot.deadline = Some(Instant::now() + CLIENTS_TIMEOUT);
        } else {
            slot.close_console();
        }
        self.rouse(id);
        self.settle(id);
    }

    /// 時刻になった端末を読み、知らせる。
    fn flush_due(&mut self) {
        let groups = self.alarm.take_due();
        if groups.contains(&true) {
            for slot in self.slots.values_mut() {
                if let Some(Flushing::At(group)) = slot.flushing
                    && groups[group]
                {
                    slot.flushing = Some(Flushing::Now);
                    if slot.client.urgent() {
                        self.due.push_front(slot.id);
                    } else {
                        self.due.push_back(slot.id);
                    }
                }
            }
        }
        while let Some(id) = self.due.pop_front() {
            self.read_rested(id);
            let Some(slot) = self.slots.get(&id) else {
                continue;
            };
            if slot.client.urgent() {
                self.tell(id);
                continue;
            }
            // 読んだ中身によっては、もう知らせてある。
            if slot.flushing == Some(Flushing::Now) {
                self.due_read.push(id);
            }
            // ほかの端末は、1 回の周回で 1 個ずつ読む。続けて読むと、その間に届いた打鍵を待たせる。
            break;
        }
        if self.due.is_empty() {
            // 知らせるのは、全部を読んでからにする。1 つずつ知らせると、受け取る側が何度も起きる。
            while let Some(id) = self.due_read.pop() {
                self.tell(id);
            }
        }
    }

    /// 頼まれていれば、時刻を待たずに知らせる。
    fn flush(&mut self, id: usize) {
        if let Some(slot) = self.slots.get_mut(&id)
            && slot.flushing.is_some()
        {
            slot.flushing = Some(Flushing::Now);
            self.read_rested(id);
            self.tell(id);
        }
    }

    /// 休んでいる間に届いた分を 1 回だけ読む。その後は、いつもどおりに次を待つ。
    fn read_rested(&mut self, id: usize) {
        if let Some(slot) = self.slots.get_mut(&id)
            && std::mem::take(&mut slot.resting)
        {
            self.read(id, 1);
        }
    }

    /// 時刻になった端末に知らせる。先に知らせた端末には、何もしない。
    fn tell(&mut self, id: usize) {
        if let Some(slot) = self.slots.get_mut(&id)
            && slot.flushing == Some(Flushing::Now)
        {
            slot.flush();
        }
    }

    fn expire(&mut self) {
        let now = Instant::now();
        for slot in self.slots.values_mut() {
            if slot.size.is_some_and(|(_, _, at)| at <= now) {
                slot.resize();
            }
        }
        let due: Vec<usize> = self
            .slots
            .iter()
            .filter(|(_, slot)| slot.deadline.is_some_and(|at| at <= now))
            .map(|(&id, _)| id)
            .collect();
        for id in due {
            let Some(slot) = self.slots.get_mut(&id) else {
                continue;
            };
            if slot.paused {
                // 受け取る側が止まっている間は、出力の終わりまで読めない。
                slot.deadline = Some(now + CLIENTS_TIMEOUT);
            } else if slot.console.is_some() {
                // 出力だけが終わり、子がコンソールから離れて動いていることもある。子は止めない。
                slot.ended = true;
                slot.close_console();
                self.settle(id);
            } else {
                // 終わりが届かない。読み取りを取り消して、待つのをやめる。
                slot.deadline = None;
                slot.detached = false;
                slot.abandoned = true;
                // SAFETY: 出したままの読み書きを取り消す。終わったことは完了ポートに届く。
                unsafe {
                    if let (Some(output), true) = (&slot.output, slot.reading) {
                        CancelIoEx(output.as_raw(), &*slot.read);
                    }
                    if let (Some(input), true) = (&slot.input, slot.writing) {
                        CancelIoEx(input.as_raw(), &*slot.write);
                    }
                }
                self.enqueue(id);
                self.settle(id);
            }
        }
    }

    /// 後始末が済んでいれば、終わりを知らせて捨てる。
    fn settle(&mut self, id: usize) {
        if !self.slots.get(&id).is_some_and(Slot::finished) {
            return;
        }
        let Some(slot) = self.slots.remove(&id) else {
            return;
        };
        let Slot {
            client,
            closing,
            code,
            failure,
            exit,
            child,
            console,
            input,
            ..
        } = slot;
        drop((exit, input, console, child));
        if !closing {
            let result = failure.map_or(Ok(code), Err);
            let _ = catch_unwind(AssertUnwindSafe(|| client.end(result)));
        }
        *lock(&self.shared.active) -= 1;
        self.shared.idle.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handle::{ReadOutcome, read, write_all};
    use crate::{Backend, EnvPlan, open_process_for_query, wait_process};
    use std::sync::mpsc::{Receiver, Sender, channel};

    fn shared() -> Arc<Shared> {
        // SAFETY: 新しいポートを作る形である。
        let port = unsafe {
            OwnedHandle::from_raw(CreateIoCompletionPort(
                INVALID_HANDLE_VALUE,
                null_mut(),
                0,
                1,
            ))
        };
        Arc::new(Shared {
            port: port.unwrap(),
            inbox: Mutex::default(),
            helpers: Mutex::default(),
            active: Mutex::default(),
            idle: Condvar::new(),
        })
    }

    struct Silent;

    impl Client for Silent {
        fn started(&mut self, _: u32) {}
        fn output(&mut self, _: &[u8]) -> Flow {
            Flow::default()
        }
        fn next(&mut self, _: &mut Vec<u8>) -> Action {
            Action::Wait
        }
        fn answer(&mut self, _: bool) {}
        fn flush(&mut self) {}
        fn end(self: Box<Self>, _: io::Result<Option<u32>>) {}
    }

    #[test]
    fn an_empty_write_is_not_the_end_of_the_output() {
        let (output, writer) = overlapped_pipe(true, 4096).unwrap();
        // SAFETY: 名前の無いイベントと、このテストだけが使うパイプである。
        let event = unsafe { OwnedHandle::from_raw(CreateEventW(null(), 1, 0, null())) }.unwrap();
        let mut slot = Slot::new(1, &shared(), Box::new(Silent));
        slot.output = Some(output);
        let mut buffer = [0; 16];
        write_all(&writer, b"abc").unwrap();
        assert!(slot.wait_for_output(&mut buffer).is_none());
        assert!(matches!(
            slot.receive(&mut buffer, &event),
            Received::Data(3)
        ));
        assert_eq!(&buffer[..3], b"abc");
        // 届いたと知らされた後で、読むものが無かった場合。待たずに戻る。
        assert!(matches!(
            slot.receive(&mut buffer, &event),
            Received::Data(0)
        ));
        drop(writer);
        assert!(matches!(
            slot.wait_for_output(&mut buffer),
            Some(Received::End(None))
        ));
    }

    /// 読まれた順番を記録する。
    struct Reader {
        id: usize,
        urgent: bool,
        order: Arc<Mutex<Vec<usize>>>,
    }

    impl Client for Reader {
        fn started(&mut self, _: u32) {}
        fn output(&mut self, _: &[u8]) -> Flow {
            lock(&self.order).push(self.id);
            Flow::default()
        }
        fn next(&mut self, _: &mut Vec<u8>) -> Action {
            Action::Wait
        }
        fn answer(&mut self, _: bool) {}
        fn flush(&mut self) {}
        fn urgent(&self) -> bool {
            self.urgent
        }
        fn end(self: Box<Self>, _: io::Result<Option<u32>>) {}
    }

    #[test]
    fn the_visible_console_is_read_first_and_the_others_in_turn() {
        // SAFETY: 名前の無いイベントである。
        let event = unsafe { OwnedHandle::from_raw(CreateEventW(null(), 1, 0, null())) }.unwrap();
        let mut worker = Worker::new(shared(), event);
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut writers = Vec::new();
        for id in 1..=3 {
            // 試験の間、読むものが無くならない量を書いておく。
            const BYTES: usize = 3 * READ_TURNS * READ_BYTES;
            let (output, writer) = overlapped_pipe(true, BYTES as u32).unwrap();
            write_all(&writer, &vec![b'x'; BYTES]).unwrap();
            writers.push(writer);
            let reader = Reader {
                id,
                urgent: id == 2,
                order: order.clone(),
            };
            let mut slot = Slot::new(id, &worker.shared, Box::new(reader));
            slot.output = Some(output);
            worker.slots.insert(id, slot);
            worker.enqueue(id);
        }
        worker.read_next();
        worker.read_next();
        assert_eq!(*lock(&order), [2, 2, 2, 2, 1, 2, 2, 2, 2, 3]);
        assert_eq!(worker.turns, [1, 2, 3]);
    }

    #[derive(Debug, PartialEq)]
    enum Seen {
        Output(usize, &'static [u8]),
        Flushed(usize),
        /// 入力を書く。値は、まだ読んでいない出力のバイト数。
        Writing(usize, usize),
    }

    /// 出力を受け取るたびに、後で知らせるように頼む。`PARTS` の最後だけは、すぐに知らせたことにする。
    /// 時刻は、試験の間には来ない。
    struct Sleeper {
        id: usize,
        urgent: bool,
        rest: bool,
        /// 知らせるまでの時間。
        wait: Arc<Mutex<Duration>>,
        /// 次に 1 回だけ返す指示。
        action: Arc<Mutex<Option<Action>>>,
        seen: Arc<Mutex<Vec<Seen>>>,
    }

    const PARTS: [&[u8]; 4] = [b"first", b"second", b"third", b"urgent"];

    impl Client for Sleeper {
        fn started(&mut self, _: u32) {}
        fn output(&mut self, bytes: &[u8]) -> Flow {
            let part = PARTS.into_iter().find(|part| *part == bytes).unwrap();
            lock(&self.seen).push(Seen::Output(self.id, part));
            if part == PARTS[3] {
                return Flow::default();
            }
            Flow {
                pause: false,
                flush: Some(Flush {
                    at: Instant::now() + *lock(&self.wait),
                    rest: self.rest,
                }),
            }
        }
        fn next(&mut self, _: &mut Vec<u8>) -> Action {
            lock(&self.action).take().unwrap_or_default()
        }
        fn writing(&mut self, unread: usize) {
            lock(&self.seen).push(Seen::Writing(self.id, unread));
        }
        fn answer(&mut self, _: bool) {
            panic!("試験のための異常終了");
        }
        fn flush(&mut self) {
            lock(&self.seen).push(Seen::Flushed(self.id));
        }
        fn urgent(&self) -> bool {
            self.urgent
        }
        fn end(self: Box<Self>, _: io::Result<Option<u32>>) {}
    }

    /// 入出力のスレッドの処理を、1 つずつ動かす。端末の番号は 1 から始まる。
    struct Bench {
        worker: Worker,
        writers: Vec<OwnedHandle>,
        wait: Arc<Mutex<Duration>>,
        action: Arc<Mutex<Option<Action>>>,
        seen: Arc<Mutex<Vec<Seen>>>,
    }

    impl Bench {
        /// `urgent` の数だけ端末を作り、最初の出力を 1 回ずつ読ませる。
        fn new(urgent: &[bool], rest: bool) -> Self {
            // SAFETY: 名前の無いイベントである。
            let event =
                unsafe { OwnedHandle::from_raw(CreateEventW(null(), 1, 0, null())) }.unwrap();
            let mut bench = Self {
                worker: Worker::new(shared(), event),
                writers: Vec::new(),
                wait: Arc::new(Mutex::new(LIMIT)),
                action: Arc::default(),
                seen: Arc::default(),
            };
            for (id, &urgent) in (1..).zip(urgent) {
                let (output, writer) = overlapped_pipe(true, READ_BYTES as u32).unwrap();
                bench.writers.push(writer);
                let client = Sleeper {
                    id,
                    urgent,
                    rest,
                    wait: bench.wait.clone(),
                    action: bench.action.clone(),
                    seen: bench.seen.clone(),
                };
                let mut slot = Slot::new(id, &bench.worker.shared, Box::new(client));
                slot.opening = false;
                slot.output = Some(output);
                bench.worker.slots.insert(id, slot);
                bench.write(id, PARTS[0]);
                bench.worker.enqueue(id);
                bench.worker.read_next();
                assert_eq!(bench.seen(), [Seen::Output(id, PARTS[0])]);
            }
            *lock(&bench.worker.shared.active) = urgent.len();
            bench
        }

        fn write(&self, id: usize, bytes: &[u8]) {
            write_all(&self.writers[id - 1], bytes).unwrap();
        }

        /// 出したままの読み取りが終わるのを待ち、入出力のスレッドに伝える。
        fn finish_read(&mut self, id: usize) {
            let slot = self.slot(id);
            assert!(slot.reading);
            let output = slot.output.as_ref().unwrap().as_raw();
            // SAFETY: 出したままの読み取りの結果を待つ。
            unsafe { GetOverlappedResult(output, &*slot.read, &mut 0, 1) };
            self.worker.read_done(id);
            self.worker.read_next();
        }

        fn seen(&self) -> Vec<Seen> {
            std::mem::take(&mut lock(&self.seen))
        }

        fn slot(&mut self, id: usize) -> &mut Slot {
            self.worker.slots.get_mut(&id).unwrap()
        }

        /// [`Alarm::due`] の組の時刻が来たことにする。タイマーが鳴ったことは届いていない。
        fn pass(&mut self, group: usize) {
            self.pass_one(group);
            while !self.worker.due.is_empty() {
                self.worker.flush_due();
            }
        }

        /// 時刻が来た後の、1 回の周回だけを動かす。
        fn pass_one(&mut self, group: usize) {
            assert!(self.worker.alarm.due[group].is_some());
            self.worker.alarm.due[group] = Some(Instant::now());
            self.worker.flush_due();
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            for slot in self.worker.slots.values().filter(|slot| slot.reading) {
                let output = slot.output.as_ref().unwrap().as_raw();
                // SAFETY: 出したままの読み取りを取り消し、OS が使い終えるのを待つ。
                unsafe {
                    CancelIoEx(output, &*slot.read);
                    GetOverlappedResult(output, &*slot.read, &mut 0, 1);
                }
            }
        }
    }

    #[test]
    fn output_that_ends_during_a_rest_is_told_at_the_deadline() {
        // 休んでいる間に届いた分がある場合と、無い場合。
        for more in [true, false] {
            let mut bench = Bench::new(&[false], true);
            if more {
                bench.write(1, PARTS[1]);
            }
            bench.worker.enqueue(1);
            bench.worker.read_next();
            bench.worker.flush_due();
            assert_eq!(bench.seen(), []);
            bench.pass(1);
            let mut expected = vec![Seen::Flushed(1)];
            if more {
                expected.insert(0, Seen::Output(1, PARTS[1]));
            }
            assert_eq!(bench.seen(), expected);
            // 続けて届いた分を理由に延ばさず、次の出力を待っている。
            assert_eq!(bench.worker.alarm.next(), None);
            let slot = bench.slot(1);
            assert!(slot.reading && !slot.resting && slot.flushing.is_none());
        }
    }

    #[test]
    fn a_rest_ends_early_when_something_else_happens() {
        let notify = |action| (Some(action), Message::Notify);
        for (name, (action, message)) in [
            ("入力", notify(Action::Write)),
            ("大きさの変更", notify(Action::Resize(80, 24))),
            ("前面への切り替え", (None, Message::Flush)),
            ("空き", (None, Message::Resume)),
            ("子の終了", (None, Message::Exited)),
            ("異常終了", (None, Message::Answer(true))),
            ("閉じる", (None, Message::Close)),
        ] {
            let mut bench = Bench::new(&[false], true);
            bench.write(1, PARTS[1]);
            let ending = matches!(
                message,
                Message::Exited | Message::Answer(_) | Message::Close
            );
            let dropped = ending && !matches!(message, Message::Exited);
            let flushed = matches!(message, Message::Flush);
            let typed = matches!(action, Some(Action::Write));
            *lock(&bench.action) = action;
            bench.worker.handle(1, message);
            bench.worker.read_next();
            let mut expected = Vec::new();
            if typed {
                // 休んでいる間にたまった分は、入力への返事ではない。
                expected.push(Seen::Writing(1, PARTS[1].len()));
            }
            if !dropped {
                expected.push(Seen::Output(1, PARTS[1]));
            }
            if flushed {
                expected.push(Seen::Flushed(1));
            }
            assert_eq!(bench.seen(), expected, "{name}");
            // 終わりかけの端末は、もう休まない。
            assert_eq!(bench.slot(1).reading, ending || flushed, "{name}");
            assert_eq!(bench.slot(1).resting, !(ending || flushed), "{name}");
        }
        // 何も起きなければ、休んだままである。
        let mut bench = Bench::new(&[false], true);
        bench.write(1, PARTS[1]);
        bench.worker.handle(1, Message::Notify);
        bench.worker.read_next();
        assert_eq!(bench.seen(), []);
    }

    #[test]
    fn a_short_deadline_of_the_visible_console_leaves_the_others_resting() {
        let mut bench = Bench::new(&[false, true, false], true);
        let others = bench.worker.alarm.due[1].unwrap();
        for id in 1..=3 {
            bench.write(id, PARTS[1]);
        }
        bench.pass(0);
        assert_eq!(bench.seen(), [Seen::Output(2, PARTS[1]), Seen::Flushed(2)]);
        assert!(bench.slot(1).resting && bench.slot(3).resting);
        assert_eq!(bench.worker.alarm.due, [None, Some(others)]);
        assert_eq!(bench.worker.alarm.timer.as_ref().unwrap().due, Some(others));
        // 同じ組は 1 回にまとめ、全部を読んでから知らせる。
        bench.pass(1);
        let seen = bench.seen();
        let (read, told) = seen.split_at(2);
        for id in [1, 3] {
            assert!(read.contains(&Seen::Output(id, PARTS[1])), "{seen:?}");
            assert!(told.contains(&Seen::Flushed(id)), "{seen:?}");
        }
        assert_eq!(seen.len(), 4);
    }

    #[test]
    fn other_consoles_are_read_one_by_one_and_told_together() {
        let mut bench = Bench::new(&[false, false, false, true], true);
        for id in 1..=3 {
            bench.write(id, PARTS[1]);
        }
        bench.pass_one(1);
        assert_eq!(bench.seen().len(), 1);
        // 次を読む前に、届いた打鍵を書く。
        *lock(&bench.action) = Some(Action::Write);
        bench.worker.handle(4, Message::Notify);
        assert_eq!(bench.seen(), [Seen::Writing(4, 0)]);
        // 表示中の端末の時刻が来たら、残りを待たずに知らせる。同じ周回で、2 個目も読む。
        bench.pass_one(0);
        let seen = bench.seen();
        assert!(seen.len() == 2 && seen[0] == Seen::Flushed(4), "{seen:?}");
        // まだ読んでいない端末が閉じられたら、読まずに、残りだけを知らせる。
        let closed = bench.worker.due[0];
        bench.worker.handle(closed, Message::Close);
        bench.worker.flush_due();
        let seen = bench.seen();
        assert_eq!(seen.len(), 2, "{seen:?}");
        for id in (1..=3).filter(|&id| id != closed) {
            assert!(seen.contains(&Seen::Flushed(id)), "{seen:?}");
        }
        assert!(bench.worker.due.is_empty() && bench.worker.due_read.is_empty());
    }

    #[test]
    fn everyone_who_waited_for_a_deadline_is_told() {
        let mut bench = Bench::new(&[true, false, true, false], true);
        // 表示中の端末の時刻を頼んだ後で、背面に移った。
        bench.slot(2).flushing = Some(Flushing::At(0));
        for id in 1..=4 {
            bench.write(id, PARTS[1]);
        }
        bench.pass(0);
        let seen = bench.seen();
        assert_eq!(seen.len(), 6, "{seen:?}");
        for id in 1..=3 {
            assert!(seen.contains(&Seen::Output(id, PARTS[1])), "{seen:?}");
            assert!(seen.contains(&Seen::Flushed(id)), "{seen:?}");
            assert!(bench.slot(id).reading && !bench.slot(id).resting);
        }
        assert!(bench.slot(4).resting);
    }

    #[test]
    fn a_console_told_while_it_was_read_is_not_told_again() {
        let mut bench = Bench::new(&[false; 2], true);
        for id in 1..=2 {
            bench.write(id, PARTS[3]);
        }
        bench.pass_one(1);
        assert!(bench.worker.due_read.is_empty());
        let told = 3 - bench.worker.due[0];
        // 続きが届いて新しい時刻を頼んでも、いまの組と一緒には知らせない。
        bench.write(told, PARTS[1]);
        bench.finish_read(told);
        bench.worker.flush_due();
        let seen = bench.seen();
        assert!(!seen.contains(&Seen::Flushed(told)), "{seen:?}");
        assert_eq!(bench.slot(told).flushing, Some(Flushing::At(1)));
        assert!(bench.slot(told).resting && bench.worker.due.is_empty());
        bench.pass(1);
        assert_eq!(bench.seen(), [Seen::Flushed(told)]);
    }

    #[test]
    fn a_deadline_that_passes_again_does_not_read_anyone_twice() {
        let mut bench = Bench::new(&[false; 3], true);
        for id in 1..=3 {
            bench.write(id, PARTS[1]);
        }
        bench.pass_one(1);
        // 読み終えた端末に続きが届いても、知らせるまでは、次の時刻を頼まない。
        let first = bench.worker.due_read[0];
        bench.write(first, PARTS[2]);
        bench.finish_read(first);
        assert_eq!(bench.worker.alarm.next(), None);
        assert!(!bench.slot(first).resting);
        // ほかの端末が頼んだ時刻が、残りを読んでいる間に来る。
        assert!(bench.worker.alarm.set(1, Instant::now()));
        bench.pass_one(1);
        assert_eq!(
            (bench.worker.due.len(), bench.worker.due_read.len()),
            (1, 2)
        );
        bench.worker.flush_due();
        let seen = bench.seen();
        assert_eq!(seen.len(), 7, "{seen:?}");
        assert!(
            seen[4..]
                .iter()
                .all(|seen| matches!(seen, Seen::Flushed(_)))
        );
        for id in 1..=3 {
            assert!(seen.contains(&Seen::Flushed(id)), "{seen:?}");
        }
    }

    #[test]
    fn a_console_can_ask_for_an_earlier_deadline() {
        let mut bench = Bench::new(&[false], false);
        let first = bench.worker.alarm.due[1].unwrap();
        // 遅い時刻は、すでに頼んである分にまとめる。
        bench.write(1, PARTS[1]);
        bench.finish_read(1);
        assert_eq!(bench.worker.alarm.due[1], Some(first));
        *lock(&bench.wait) = LIMIT / 2;
        bench.write(1, PARTS[2]);
        bench.finish_read(1);
        let earlier = bench.worker.alarm.due[1].unwrap();
        assert!(earlier < first);
        assert_eq!(
            bench.worker.alarm.timer.as_ref().unwrap().due,
            Some(earlier)
        );
        // 時刻になって読んだ分では、次の時刻を頼まない。
        bench.slot(1).resting = true;
        bench.pass(1);
        assert_eq!(bench.worker.alarm.next(), None);
    }

    #[test]
    fn a_console_that_must_not_rest_is_read_until_the_deadline() {
        let mut bench = Bench::new(&[false], false);
        for part in &PARTS[1..3] {
            bench.write(1, part);
            bench.finish_read(1);
            assert_eq!(bench.seen(), [Seen::Output(1, part)]);
        }
        bench.pass(1);
        assert_eq!(bench.seen(), [Seen::Flushed(1)]);
    }

    #[test]
    fn a_deadline_passes_without_the_timer() {
        let mut bench = Bench::new(&[false], true);
        // タイマーが鳴ったことが届かなくても、時間切れで起きる。
        assert!(bench.worker.timeout() <= LIMIT.as_millis() as u32 + 1);
        bench.pass(1);
        assert_eq!(bench.worker.timeout(), INFINITE);
        assert_eq!(bench.seen(), [Seen::Flushed(1)]);

        // タイマーが無ければ、毎回すぐに知らせて、読み続ける。
        bench.worker.alarm.timer = None;
        bench.write(1, PARTS[1]);
        bench.finish_read(1);
        assert_eq!(bench.seen(), [Seen::Output(1, PARTS[1]), Seen::Flushed(1)]);
        assert!(bench.slot(1).reading && !bench.slot(1).resting);
        assert_eq!(bench.worker.alarm.next(), None);
    }

    #[test]
    fn output_before_the_end_is_told_once_and_without_waiting_for_the_child() {
        let mut bench = Bench::new(&[false], false);
        bench.writers.clear();
        bench.finish_read(1);
        assert_eq!(bench.seen(), [Seen::Flushed(1)]);
        // 休んでいる間に終わっていたら、時刻になってから気付く。
        let mut bench = Bench::new(&[false], true);
        bench.writers.clear();
        bench.pass(1);
        assert_eq!(bench.seen(), [Seen::Flushed(1)]);
        assert!(bench.slot(1).output.is_none());
    }

    #[test]
    fn a_resting_console_that_never_ends_is_given_up() {
        let mut bench = Bench::new(&[false], true);
        let slot = bench.slot(1);
        assert!(slot.resting);
        slot.closing = true;
        slot.deadline = Some(Instant::now());
        bench.worker.expire();
        bench.worker.read_next();
        assert!(bench.worker.slots.is_empty());
    }

    /// 届いたものを試験へ渡す。`pause` なら、出力を 1 回受け取るたびに止まる。
    struct Tester {
        paste: Vec<u8>,
        pause: bool,
        output: Sender<Vec<u8>>,
        ended: Sender<io::Result<Option<u32>>>,
    }

    impl Client for Tester {
        fn started(&mut self, _: u32) {}
        fn output(&mut self, bytes: &[u8]) -> Flow {
            let _ = self.output.send(bytes.to_vec());
            Flow {
                pause: self.pause,
                flush: None,
            }
        }
        fn next(&mut self, data: &mut Vec<u8>) -> Action {
            data.append(&mut self.paste);
            if data.is_empty() {
                Action::Wait
            } else {
                Action::Write
            }
        }
        fn answer(&mut self, _: bool) {}
        fn flush(&mut self) {}
        fn end(self: Box<Self>, result: io::Result<Option<u32>>) {
            let _ = self.ended.send(result);
        }
    }

    /// 本物の子を動かし、読み書きの相手だけを試験が務める端末。
    struct Tab {
        handle: Handle,
        output: Receiver<Vec<u8>>,
        ended: Receiver<io::Result<Option<u32>>>,
        ends: Ends,
    }

    struct Ends {
        child: OwnedHandle,
        /// 端末が読む出力を書く端と、端末が書いた入力を読む端。
        writer: OwnedHandle,
        reader: OwnedHandle,
        /// 本物の疑似コンソールの端。閉じると、子が終わらされる。
        _console: (OwnedHandle, OwnedHandle),
    }

    impl Tab {
        fn open(hub: &Hub, command: &'static str, paste: Vec<u8>, pause: bool) -> Self {
            let (output, outputs) = channel();
            let (ended, results) = channel();
            let (keep, kept) = channel();
            let client = Tester {
                paste,
                pause,
                output,
                ended,
            };
            let handle = hub.open(
                |_| Box::new(client),
                move || {
                    let env = EnvPlan::product();
                    let options = SessionOptions::new(&Backend::Inbox, command, &env);
                    let mut connection = Connection::open(&options)?;
                    let (output, writer) = overlapped_pipe(true, 64 * 1024)?;
                    let (input, reader) = overlapped_pipe(false, 4096)?;
                    let _ = keep.send(Ends {
                        child: open_process_for_query(connection.child.pid())?,
                        writer,
                        reader,
                        _console: (
                            std::mem::replace(&mut connection.output, output),
                            std::mem::replace(&mut connection.input, input),
                        ),
                    });
                    Ok(connection)
                },
            );
            Self {
                handle,
                output: outputs,
                ended: results,
                ends: kept.recv_timeout(LIMIT).unwrap(),
            }
        }

        /// 子が終わり、入出力のスレッドがそれを知るまで待つ。
        fn wait_for_child(&self) {
            assert!(wait_process(&self.ends.child, 20_000).unwrap().is_some());
            thread::sleep(Duration::from_millis(100));
        }
    }

    const LIMIT: Duration = Duration::from_secs(20);

    #[test]
    fn a_child_that_left_the_console_does_not_keep_the_tab_open() {
        let hub = Hub::new().unwrap();
        let tab = Tab::open(&hub, "cmd.exe /d /q /k", Vec::new(), false);
        // 子が動いているのに、出力だけが終わった。
        drop(tab.ends.writer);
        let result = tab.ended.recv_timeout(LIMIT).unwrap();
        assert!(matches!(result, Ok(None)), "{result:?}");
        assert!(hub.wait_idle(LIMIT));
    }

    #[test]
    fn the_end_does_not_wait_for_a_deadline_after_the_last_write() {
        let hub = Hub::new().unwrap();
        // 読まれない入力が残っている間に子が終わり、出力も終わる。
        let tab = Tab::open(&hub, "cmd.exe /d /c exit 3", vec![b'a'; 100_000], false);
        tab.wait_for_child();
        drop(tab.ends.writer);
        thread::sleep(Duration::from_millis(100));
        assert!(tab.ended.try_recv().is_err());
        let start = Instant::now();
        drop(tab.ends.reader);
        let result = tab.ended.recv_timeout(LIMIT).unwrap();
        assert!(matches!(result, Ok(Some(3))), "{result:?}");
        assert!(start.elapsed() < CLIENTS_TIMEOUT / 2);
    }

    #[test]
    fn a_large_input_arrives_once_and_in_order() {
        let hub = Hub::new().unwrap();
        let bytes: Vec<u8> = (0..300_001u32).map(|n| (n ^ (n / 251)) as u8).collect();
        let tab = Tab::open(&hub, "cmd.exe /d /q /k", bytes.clone(), false);
        let mut seen = Vec::new();
        let mut buffer = [0; 4096];
        while seen.len() < bytes.len() {
            let ReadOutcome::Data(n) = read(&tab.ends.reader, &mut buffer).unwrap() else {
                panic!("{} バイトで終わった", seen.len());
            };
            seen.extend_from_slice(&buffer[..n]);
        }
        assert!(seen == bytes);
        tab.handle.close();
        assert!(hub.wait_idle(LIMIT));
    }

    #[test]
    fn output_is_kept_for_a_receiver_that_stops_past_the_deadline() {
        let hub = Hub::new().unwrap();
        let tab = Tab::open(&hub, "cmd.exe /d /c exit 0", Vec::new(), true);
        write_all(&tab.ends.writer, b"first").unwrap();
        assert_eq!(tab.output.recv_timeout(LIMIT).unwrap(), b"first");
        tab.wait_for_child();
        write_all(&tab.ends.writer, b"second").unwrap();
        thread::sleep(CLIENTS_TIMEOUT + CLOSE_TIMEOUT);
        assert!(tab.output.try_recv().is_err() && tab.ended.try_recv().is_err());
        tab.handle.resume();
        assert_eq!(tab.output.recv_timeout(LIMIT).unwrap(), b"second");
        drop(tab.ends.writer);
        tab.handle.resume();
        let result = tab.ended.recv_timeout(LIMIT).unwrap();
        assert!(matches!(result, Ok(Some(0))), "{result:?}");
    }

    #[test]
    fn an_output_that_never_ends_is_given_up() {
        for close in [true, false] {
            let hub = Hub::new().unwrap();
            let tab = Tab::open(&hub, "cmd.exe /d /c exit 0", Vec::new(), false);
            if close {
                tab.handle.close();
            } else {
                let result = tab.ended.recv_timeout(LIMIT).unwrap();
                assert!(matches!(result, Ok(Some(0))), "{result:?}");
            }
            assert!(hub.wait_idle(LIMIT));
        }
    }

    #[test]
    fn an_output_that_keeps_flowing_after_the_close_is_given_up() {
        let hub = Hub::new().unwrap();
        let tab = Tab::open(&hub, "cmd.exe /d /q /k", Vec::new(), false);
        tab.handle.close();
        let writer = tab.ends.writer;
        // 読む側が閉じると、書けなくなって終わる。
        let flow = thread::spawn(move || while write_all(&writer, &[b'x'; 4096]).is_ok() {});
        assert!(hub.wait_idle(LIMIT));
        flow.join().unwrap();
    }
}
