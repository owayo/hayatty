//! One thread reads, writes and ends every terminal. Helpers start the shells.
//!
//! Each round first does what the UI asked for. It then reads the selected tab and one of
//! the others, and at last does what has become due. The thread waits in `kevent` only.
//! Whatever can block belongs on a helper, and whatever takes time is a deadline of its tab.
use super::{Outbox, launch::Started, reader::Reader, tab::Phase, tab::Tab};
use crate::shell::{Input, Output, Worker};
use std::{
    collections::{BTreeMap, VecDeque},
    io,
    mem::MaybeUninit,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{
            AtomicBool, AtomicUsize,
            Ordering::{Acquire, Relaxed, Release},
        },
        mpsc::Receiver,
    },
    thread,
    time::{Duration, Instant},
};

/// Threads that do what can block. They end when nothing is left to do.
const HELPERS: usize = 3;
/// So many of them start shells. A folder that never answers cannot stop the other one.
const OPENINGS: usize = 2;
/// What was typed usually comes back within this time.
const ECHO: Duration = Duration::from_millis(1);

pub(super) enum Message {
    Opened(Box<Tab>),
    /// The queue of the tab has input.
    Input,
    /// The mailbox has room again.
    Resume,
    Close,
}

#[derive(Default)]
struct Inbox {
    messages: Vec<(usize, Message)>,
    /// The I/O thread saw no message and waits, or is about to.
    sleeping: bool,
}

type Job = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Helpers {
    openings: VecDeque<Job>,
    others: VecDeque<Job>,
    running: usize,
    opening: usize,
}

impl Helpers {
    /// The next job, and whether it starts a shell.
    fn next(&mut self) -> Option<(Job, bool)> {
        if let Some(job) = self.others.pop_front() {
            return Some((job, false));
        }
        if self.opening == OPENINGS {
            return None;
        }
        self.openings.pop_front().map(|job| (job, true))
    }
}

pub(super) struct Shared {
    /// The I/O thread waits here for the terminals, the shells and `wake`.
    queue: OwnedFd,
    inbox: Mutex<Inbox>,
    /// Input or a close request is in the inbox, for whichever tab. Reads end early while
    /// this is set.
    pub(super) signaled: AtomicBool,
    helpers: Mutex<Helpers>,
    /// Whether the I/O thread runs.
    started: Mutex<bool>,
    /// Tab numbers start with 1 and are never used again, unlike descriptors and PIDs.
    next: AtomicUsize,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn event(ident: usize, filter: i16, flags: u16, fflags: u32, id: usize) -> libc::kevent {
    libc::kevent {
        ident,
        filter,
        flags,
        fflags,
        data: 0,
        udata: ptr::without_provenance_mut(id),
    }
}

impl Shared {
    pub(super) fn register(&self, change: libc::kevent) -> io::Result<()> {
        loop {
            let fd = self.queue.as_raw_fd();
            // SAFETY: one initialized change, no output entries. This call does not wait.
            if unsafe { libc::kevent(fd, &change, 1, ptr::null_mut(), 0, ptr::null()) } >= 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }

    fn post(&self, id: usize, message: Message) {
        let mut inbox = lock(&self.inbox);
        if matches!(message, Message::Input | Message::Close) {
            self.signaled.store(true, Relaxed);
        }
        inbox.messages.push((id, message));
        let sleeping = std::mem::take(&mut inbox.sleeping);
        drop(inbox);
        // The trigger is kept until the thread has seen it, even if it does not wait yet.
        if sleeping
            && self
                .register(event(0, libc::EVFILT_USER, 0, libc::NOTE_TRIGGER, 0))
                .is_err()
        {
            // The next message tries again.
            lock(&self.inbox).sleeping = true;
        }
    }

    /// Whether the I/O thread may wait. The next message wakes it from now on.
    fn rest(&self) -> bool {
        let mut inbox = lock(&self.inbox);
        inbox.sleeping = inbox.messages.is_empty();
        inbox.sleeping
    }

    fn take(&self, messages: &mut Vec<(usize, Message)>) {
        let mut inbox = lock(&self.inbox);
        inbox.sleeping = false;
        // Under the same lock as the messages, so none can go unnoticed.
        self.signaled.store(false, Relaxed);
        std::mem::swap(&mut inbox.messages, messages);
    }

    /// Run `job` on a helper. If this fails, the job is dropped.
    pub(super) fn help(self: &Arc<Self>, job: Job, opening: bool) -> io::Result<()> {
        let mut helpers = lock(&self.helpers);
        if opening {
            helpers.openings.push_back(job);
        } else {
            helpers.others.push_back(job);
        }
        let waits = opening && helpers.opening + helpers.openings.len() > OPENINGS;
        if waits || helpers.running == HELPERS {
            // Those that run look for more before they end.
            return Ok(());
        }
        let shared = self.clone();
        let spawned = thread::Builder::new()
            .name("pty-helper".into())
            .spawn(move || shared.work());
        match spawned {
            Ok(_) => helpers.running += 1,
            Err(_) if helpers.running > 0 => {}
            Err(err) => {
                let job = if opening {
                    helpers.openings.pop_back()
                } else {
                    helpers.others.pop_back()
                };
                drop(helpers);
                drop(job);
                return Err(err);
            }
        }
        Ok(())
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
            let _ = catch_unwind(AssertUnwindSafe(job));
        }
    }

    /// Start the I/O thread with the first shell. If that fails, the next one tries again.
    fn start(self: &Arc<Self>) -> io::Result<()> {
        let mut started = lock(&self.started);
        if !*started {
            let shared = self.clone();
            thread::Builder::new()
                .name("pty-io".into())
                .spawn(move || Io::new(shared).run())?;
            *started = true;
        }
        Ok(())
    }
}

/// Requests to one terminal. They come from any thread and never wait.
pub(super) struct Handle {
    shared: Arc<Shared>,
    id: usize,
    closed: Arc<AtomicBool>,
}

impl Handle {
    pub(super) fn notify(&self) {
        self.shared.post(self.id, Message::Input);
    }

    pub(super) fn resume(&self) {
        self.shared.post(self.id, Message::Resume);
    }

    pub(super) fn close(&self) {
        // The message is lost on a tab whose shell has not started. That looks here later.
        self.closed.store(true, Release);
        self.shared.post(self.id, Message::Close);
    }
}

/// What all terminals share. Its threads start when they are needed.
pub(super) struct Hub(pub(super) Arc<Shared>);

impl Hub {
    pub(super) fn new() -> io::Result<Self> {
        // SAFETY: kqueue returns a fresh descriptor, private to this process.
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let shared = Shared {
            // SAFETY: take ownership of the successful kqueue result once.
            queue: unsafe { OwnedFd::from_raw_fd(fd) },
            inbox: Mutex::default(),
            signaled: AtomicBool::new(false),
            helpers: Mutex::default(),
            started: Mutex::new(false),
            next: AtomicUsize::new(1),
        };
        shared.register(event(
            0,
            libc::EVFILT_USER,
            libc::EV_ADD | libc::EV_CLEAR,
            0,
            0,
        ))?;
        Ok(Self(Arc::new(shared)))
    }

    fn handle(&self) -> Handle {
        Handle {
            shared: self.0.clone(),
            id: self.0.next.fetch_add(1, Relaxed),
            closed: Arc::default(),
        }
    }

    /// Hand over a shell that runs already.
    #[cfg(test)]
    pub(super) fn attach(
        &self,
        input: Receiver<Input>,
        output: Outbox,
        started: Started,
    ) -> Handle {
        let handle = self.handle();
        let closed = handle.closed.clone();
        let tab = Tab::new(handle.id, started, input, output, closed, Worker::start());
        self.0.post(handle.id, Message::Opened(Box::new(tab)));
        handle
    }

    /// Start a shell with `connect` on a helper, then read and write its terminal.
    pub(super) fn open(
        &self,
        input: Receiver<Input>,
        mut output: Outbox,
        connect: impl FnOnce() -> io::Result<Started> + Send + 'static,
    ) -> io::Result<Handle> {
        let handle = self.handle();
        let (shared, id, closed) = (self.0.clone(), handle.id, handle.closed.clone());
        let worker = Worker::start();
        let job = move || {
            if closed.load(Acquire) {
                return;
            }
            let result = shared.start().and_then(|()| {
                catch_unwind(AssertUnwindSafe(connect)).unwrap_or_else(|_| {
                    Err(io::Error::other(tr!(
                        "起動の処理が異常終了した",
                        "Starting the shell failed unexpectedly"
                    )))
                })
            });
            match result {
                Ok(started) => {
                    let tab = Tab::new(id, started, input, output, closed, worker);
                    shared.post(id, Message::Opened(Box::new(tab)));
                }
                Err(err) => {
                    output.send(Output::End(err.to_string()));
                    drop(worker);
                }
            }
        };
        self.0.help(Box::new(job), true)?;
        Ok(handle)
    }
}

/// The I/O thread.
pub(super) struct Io {
    shared: Arc<Shared>,
    pub(super) tabs: BTreeMap<usize, Box<Tab>>,
    /// Tabs that have something to read, the one that waits longest first.
    turns: VecDeque<usize>,
    /// Tabs that wait for events which are turned off.
    armed: Vec<usize>,
    /// When to tell the UI about the output of all tabs that are not selected.
    flush: Option<Instant>,
    /// No tab has anything else to do before this. It can be too early, but never too late.
    due: Option<Instant>,
    /// When the UI last sent input.
    typed: Option<Instant>,
    reader: Reader,
    messages: Vec<(usize, Message)>,
    changes: Vec<libc::kevent>,
}

impl Io {
    pub(super) fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            tabs: BTreeMap::new(),
            turns: VecDeque::new(),
            armed: Vec::new(),
            flush: None,
            due: None,
            typed: None,
            reader: Reader::new(),
            messages: Vec::new(),
            changes: Vec::new(),
        }
    }

    fn run(mut self) {
        loop {
            self.round();
        }
    }

    pub(super) fn round(&mut self) {
        let mut events = [const { MaybeUninit::uninit() }; 64];
        let events = self.wait(&mut events);
        // Write what was typed before reading what has arrived.
        let mut messages = std::mem::take(&mut self.messages);
        self.shared.take(&mut messages);
        for (id, message) in messages.drain(..) {
            self.handle(id, message);
        }
        self.messages = messages;
        for event in events {
            self.report(event);
        }
        self.read();
        self.expire();
    }

    /// Wait for a message, an event or a deadline, unless a tab waits for its turn.
    fn wait<'a>(&mut self, events: &'a mut [MaybeUninit<libc::kevent>]) -> &'a [libc::kevent] {
        self.changes.clear();
        for id in self.armed.drain(..) {
            // Only of tabs that still exist. The system uses descriptors again.
            if let Some(tab) = self.tabs.get_mut(&id) {
                tab.arm(&mut self.changes);
            }
        }
        let idle = self.turns.is_empty() && self.shared.rest();
        #[cfg(feature = "measure-ui")]
        let start = (crate::measure::pipeline::active() && !self.tabs.is_empty())
            .then(std::time::Instant::now);
        let count = loop {
            let left = if idle {
                self.deadline()
                    .map(|at| at.saturating_duration_since(Instant::now()))
            } else {
                Some(Duration::ZERO)
            };
            let timeout = left.map(|left| libc::timespec {
                tv_sec: left.as_secs() as _,
                tv_nsec: left.subsec_nanos().into(),
            });
            // SAFETY: both arrays and the timeout live through the call, with their lengths.
            let count = unsafe {
                libc::kevent(
                    self.shared.queue.as_raw_fd(),
                    self.changes.as_ptr(),
                    self.changes.len() as _,
                    events.as_mut_ptr().cast(),
                    events.len() as _,
                    timeout.as_ref().map_or(ptr::null(), ptr::from_ref),
                )
            };
            if count >= 0 {
                break count as usize;
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                self.fail(&err);
                break 0;
            }
        };
        #[cfg(feature = "measure-ui")]
        if let Some(start) = start {
            crate::measure::pipeline::waited(start);
        }
        // SAFETY: the system has written that many events.
        unsafe { events[..count].assume_init_ref() }
    }

    /// When the loop has to go on even if nothing arrives.
    fn deadline(&self) -> Option<Instant> {
        self.flush.into_iter().chain(self.due).min()
    }

    /// Without events no tab can go on. End them all, looking for the end of their shells
    /// from time to time, and keep the thread for others.
    fn fail(&mut self, err: &io::Error) {
        for id in self.tabs.keys().copied().collect::<Vec<_>>() {
            self.call(id, |tab, _, _| {
                tab.exited();
                Err(io::Error::new(err.kind(), err.to_string()))
            });
        }
        // Do not spin if this goes on.
        thread::sleep(Duration::from_millis(1));
    }

    /// Run a step of a tab and see to what the tab needs next. A panic ends only that tab.
    fn call(
        &mut self,
        id: usize,
        step: impl FnOnce(&mut Tab, &mut Reader, &Shared) -> io::Result<()>,
    ) {
        let Some(tab) = self.tabs.get_mut(&id) else {
            return;
        };
        let step = AssertUnwindSafe(|| step(tab, &mut self.reader, &self.shared));
        let result = catch_unwind(step).unwrap_or_else(|_| {
            Err(io::Error::other(tr!(
                "端末の処理が異常終了した",
                "The terminal failed unexpectedly"
            )))
        });
        if let Err(err) = result {
            tab.fail(err);
        }
        if tab.phase == Phase::Gone {
            return self.end(id);
        }
        if tab.wants_turn() {
            self.turns.push_back(id);
        }
        if tab.wants_events() {
            self.armed.push(id);
        }
        if let Some(delay) = tab.output.flush {
            self.flush.get_or_insert_with(|| Instant::now() + delay);
        }
        self.due = self.due.into_iter().chain(tab.due()).min();
    }

    fn end(&mut self, id: usize) {
        let Some(tab) = self.tabs.remove(&id) else {
            return;
        };
        if let Ok((Some(startup), worker)) = catch_unwind(AssertUnwindSafe(|| tab.end())) {
            let clean = move || {
                drop(startup);
                // The app may exit now.
                drop(worker);
            };
            // Without a helper, dropping the job cleans up here.
            let _ = self.shared.help(Box::new(clean), false);
        }
    }

    fn handle(&mut self, id: usize, message: Message) {
        match message {
            Message::Opened(tab) => {
                let watch = self.shared.register(event(
                    tab.pid(),
                    libc::EVFILT_PROC,
                    libc::EV_ADD | libc::EV_ONESHOT,
                    libc::NOTE_EXIT,
                    id,
                ));
                self.tabs.insert(id, tab);
                self.call(id, |tab, _, shared| {
                    tab.start(watch)?;
                    // What was typed before there was a terminal found no tab here.
                    tab.write(&shared.signaled)
                });
            }
            Message::Input => {
                self.typed = Some(Instant::now());
                self.call(id, |tab, _, shared| tab.typed(&shared.signaled));
            }
            Message::Resume => self.call(id, |tab, _, _| {
                tab.resume();
                Ok(())
            }),
            Message::Close => self.call(id, |tab, _, _| {
                tab.close();
                Ok(())
            }),
        }
    }

    fn report(&mut self, event: &libc::kevent) {
        // The tab may have ended since. Its number tells, whatever its descriptor is now.
        self.call(event.udata.addr(), |tab, _, shared| {
            if event.flags & libc::EV_ERROR != 0 && event.data != 0 {
                return Err(io::Error::from_raw_os_error(event.data as i32));
            }
            match event.filter {
                libc::EVFILT_READ => tab.readable(),
                libc::EVFILT_WRITE => return tab.write(&shared.signaled),
                libc::EVFILT_PROC => tab.exited(),
                _ => {}
            }
            Ok(())
        });
    }

    /// Read a batch of every selected tab that has output, then of one other tab.
    fn read(&mut self) {
        let mut other = None;
        let mut alone = true;
        for _ in 0..self.turns.len() {
            let Some(id) = self.turns.pop_front() else {
                break;
            };
            if self.tabs.get(&id).is_none_or(|tab| tab.selected()) {
                alone = false;
                self.read_batch(id, true);
            } else if other.is_none() {
                other = Some(id);
            } else {
                self.turns.push_back(id);
            }
        }
        if let Some(id) = other {
            // Waiting for a program to go on would keep others waiting, too: the tabs in
            // line, and the answer to what was typed a moment ago.
            alone &= self.turns.is_empty() && self.typed.is_none_or(|at| at.elapsed() > ECHO);
            self.read_batch(id, alone);
        }
    }

    fn read_batch(&mut self, id: usize, refill: bool) {
        self.call(id, |tab, reader, shared| {
            tab.read(reader, refill, &shared.signaled)
        });
    }

    fn expire(&mut self) {
        let now = Instant::now();
        if self.deadline().is_none_or(|at| at > now) {
            return;
        }
        let flush = self.flush.take_if(|at| *at <= now).is_some();
        let due = |tab: &Tab| {
            flush && tab.output.flush.is_some() || tab.due().is_some_and(|at| at <= now)
        };
        let ids: Vec<_> = (self.tabs.iter())
            .filter(|(_, tab)| due(tab))
            .map(|(&id, _)| id)
            .collect();
        for id in ids {
            self.call(id, |tab, _, _| {
                if flush && tab.output.flush.is_some() {
                    tab.output.tell();
                }
                tab.expire(now);
                Ok(())
            });
        }
        self.due = self.tabs.values().filter_map(|tab| tab.due()).min();
    }
}
