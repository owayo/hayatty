//! Shared by the desktop app and the history-throughput benchmark.
use hayatty_vt::{
    Terminal,
    history::{CompressJob, Compressed, CompressionQueue, Refused, release_scratch},
};
use std::{
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    time::{Duration, Instant},
};

const LOCAL_LIMIT: usize = 640 << 10;
pub const GLOBAL_LIMIT: usize = 8 << 20;
/// Idle blocks wait once this much is outstanding, so that a terminal that is
/// still writing never waits for more than about ten of them.
const IDLE_LIMIT: usize = 1 << 20;
type Wake = dyn Fn() + Send + Sync;
static WORKER: OnceLock<Option<Sender<Message>>> = OnceLock::new();
static PENDING: AtomicUsize = AtomicUsize::new(0);
pub(crate) static LAST_INPUT: Mutex<Option<Instant>> = Mutex::new(None);

pub fn enable(term: &mut Terminal, wake: &Arc<Wake>) {
    let history = term.history_mut();
    let limit = LOCAL_LIMIT.min(history.config().budget_bytes / 16);
    if limit != 0 {
        history.set_compression_queue(
            Box::new(Queue {
                limit,
                wake: std::panic::AssertUnwindSafe(Arc::downgrade(wake)),
                mailbox: None,
            }),
            limit,
        );
    }
}

// Hold both charges until installation or cancellation, including when a
// history was cleared while the worker was still using its last raw blocks.
struct Ticket {
    local: Arc<AtomicUsize>,
    bytes: usize,
    limit: usize,
}

impl Ticket {
    fn reserve(local: &Arc<AtomicUsize>, bytes: usize, limit: usize) -> Option<Self> {
        // Each history has just one producer. Only releases race it locally.
        if bytes > limit.saturating_sub(local.load(Relaxed)) {
            return None;
        }
        PENDING
            .try_update(Relaxed, Relaxed, |n| {
                n.checked_add(bytes).filter(|&next| next <= GLOBAL_LIMIT)
            })
            .ok()?;
        local.fetch_add(bytes, Relaxed);
        Some(Self {
            local: local.clone(),
            bytes,
            limit,
        })
    }

    fn busy(&self) -> bool {
        self.local.load(Relaxed) >= self.limit / 2 || PENDING.load(Relaxed) >= GLOBAL_LIMIT / 2
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.local.fetch_sub(self.bytes, Relaxed);
        PENDING.fetch_sub(self.bytes, Relaxed);
    }
}

enum Message {
    Compress(Work),
    Tidy,
}

struct Work {
    job: CompressJob,
    ticket: Ticket,
    reply: Sender<(Compressed, Ticket)>,
    wake: Weak<Wake>,
}

/// Ask for unused memory to go back to the OS once things calm down. Without a
/// worker no history has filled a block yet, and there is little to return.
pub fn tidy() {
    #[cfg(test)]
    tests::REQUESTS.set(tests::REQUESTS.get() + 1);
    if let Some(Some(worker)) = WORKER.get() {
        let _ = worker.send(Message::Tidy);
    }
}

/// The user pressed a key or used the mouse. Returning memory can hold up
/// allocations on every thread for several milliseconds, so it waits for a pause.
#[cfg(windows)]
pub fn input() {
    *LAST_INPUT.lock().unwrap() = Some(Instant::now());
}

struct Queue {
    limit: usize,
    // The queue only clones the weak handle. The callback runs on the worker.
    wake: std::panic::AssertUnwindSafe<Weak<Wake>>,
    mailbox: Option<Box<Mailbox>>,
}

struct Mailbox {
    tx: Sender<(Compressed, Ticket)>,
    rx: Mutex<Receiver<(Compressed, Ticket)>>,
    pending: Arc<AtomicUsize>,
}

impl Queue {
    fn offer(&mut self, job: CompressJob, limit: usize) -> Result<(), Refused> {
        let Some(worker) = WORKER.get_or_init(start) else {
            return Err(Refused::Never(job));
        };
        let mailbox = self.mailbox.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel();
            Box::new(Mailbox {
                tx,
                rx: Mutex::new(rx),
                pending: Arc::default(),
            })
        });
        let Some(ticket) = Ticket::reserve(&mailbox.pending, job.bytes(), limit) else {
            return Err(Refused::Busy(job));
        };
        let work = Work {
            job,
            ticket,
            reply: mailbox.tx.clone(),
            wake: self.wake.0.clone(),
        };
        match worker.send(Message::Compress(work)) {
            Err(mpsc::SendError(Message::Compress(work))) => Err(Refused::Never(work.job)),
            _ => Ok(()),
        }
    }
}

impl CompressionQueue for Queue {
    fn submit(&mut self, job: CompressJob) -> Result<(), CompressJob> {
        self.offer(job, self.limit)
            .map_err(|refused| match refused {
                Refused::Busy(job) | Refused::Never(job) => job,
            })
    }

    fn submit_idle(&mut self, job: CompressJob) -> Result<(), Refused> {
        let bytes = job.bytes();
        if bytes > GLOBAL_LIMIT {
            return Err(Refused::Never(job));
        }
        let waiting = PENDING.load(Relaxed);
        if waiting != 0 && waiting + bytes > IDLE_LIMIT {
            return Err(Refused::Busy(job));
        }
        // One block alone can exceed the limit of a small history. Take it when
        // this terminal has nothing else outstanding.
        self.offer(job, self.limit.max(bytes))
    }

    fn try_recv(&mut self) -> Option<Compressed> {
        let mailbox = self.mailbox.as_mut()?;
        let (result, _ticket) = mailbox.rx.get_mut().unwrap().try_recv().ok()?;
        Some(result)
    }
}

fn start() -> Option<Sender<Message>> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("history".into())
        .spawn(move || {
            let last_input = || *LAST_INPUT.lock().unwrap();
            run(&rx, last_input, || {
                return_memory();
            });
        })
        .ok()?;
    Some(tx)
}

fn run(rx: &Receiver<Message>, last_input: impl Fn() -> Option<Instant>, return_memory: impl Fn()) {
    let mut high = None;
    let mut set_priority = |busy| {
        if high != Some(busy) {
            priority(busy);
            high = Some(busy);
        }
    };
    let mut tidy = Tidy::default();
    loop {
        // Waiting blocks come first. The wait ends for good after one run.
        let message = match tidy.due(&last_input) {
            None => rx.recv().map_err(RecvTimeoutError::from),
            Some(due) => rx.recv_timeout(due.saturating_duration_since(Instant::now())),
        };
        match message {
            Ok(Message::Compress(work)) => {
                set_priority(work.ticket.busy());
                if work.reply.send((work.job.run(), work.ticket)).is_ok()
                    && let Some(wake) = work.wake.upgrade()
                {
                    wake();
                }
            }
            Ok(Message::Tidy) => tidy.ask(Instant::now()),
            // Input arrived during the wait.
            Err(RecvTimeoutError::Timeout) if tidy.due(&last_input) > Some(Instant::now()) => {}
            Err(RecvTimeoutError::Timeout) => {
                tidy.done(Instant::now());
                // Other threads may wait for the heap, so do not run at a low priority.
                set_priority(true);
                release_scratch();
                return_memory();
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// When to return memory. Several tabs often go quiet or close together.
#[derive(Default)]
struct Tidy {
    /// The first and the last request since the previous run.
    asked: Option<(Instant, Instant)>,
    ran: Option<Instant>,
}

impl Tidy {
    /// Long enough for a closed tab to have freed everything.
    const QUIET: Duration = Duration::from_secs(1);
    /// With many tabs, some may go quiet every second. Do not wait for all of them.
    const LIMIT: Duration = Duration::from_secs(10);
    /// A key rarely follows this long a pause within the few milliseconds it takes.
    const PAUSE: Duration = Duration::from_secs(2);
    const INTERVAL: Duration = Duration::from_secs(5);

    fn ask(&mut self, now: Instant) {
        let first = self.asked.map_or(now, |(first, _)| first);
        self.asked = Some((first, now));
    }

    fn due(&self, last_input: impl FnOnce() -> Option<Instant>) -> Option<Instant> {
        let (first, last) = self.asked?;
        let quiet = (last + Self::QUIET).min(first + Self::LIMIT);
        let pause = last_input().map(|input| input + Self::PAUSE);
        let apart = self.ran.map(|ran| ran + Self::INTERVAL);
        [Some(quiet), pause, apart].into_iter().max()?
    }

    fn done(&mut self, now: Instant) {
        self.asked = None;
        self.ran = Some(now);
    }
}

/// The process heap keeps what it was given after many large allocations.
#[cfg(windows)]
fn return_memory() -> bool {
    use windows_sys::Win32::System::Memory::{HeapOptimizeResources, HeapSetInformation};
    // HEAP_OPTIMIZE_RESOURCES_INFORMATION: the version, then no flags.
    let info = [1u32, 0];
    // SAFETY: the pointer and size describe `info`. No heap handle means all heaps.
    unsafe {
        HeapSetInformation(
            std::ptr::null_mut(),
            HeapOptimizeResources,
            info.as_ptr().cast(),
            size_of_val(&info),
        ) != 0
    }
}

#[cfg(not(windows))]
fn return_memory() {}

#[cfg(windows)]
fn priority(busy: bool) {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL,
    };
    let class = if busy {
        THREAD_PRIORITY_NORMAL
    } else {
        THREAD_PRIORITY_BELOW_NORMAL
    };
    // SAFETY: the pseudo-handle is used on this worker only.
    unsafe {
        SetThreadPriority(GetCurrentThread(), class);
    }
}

#[cfg(target_os = "macos")]
fn priority(busy: bool) {
    // Darwin pthread/qos.h. The benchmark also builds without a libc binding.
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(class: u32, priority: i32) -> i32;
    }
    const UTILITY: u32 = 0x11;
    const DEFAULT: u32 = 0x15;
    // SAFETY: a valid class and relative priority on the calling thread.
    unsafe {
        pthread_set_qos_class_self_np(if busy { DEFAULT } else { UTILITY }, 0);
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn priority(_: bool) {}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use hayatty_vt::HistoryConfig;
    use std::{cell::Cell, thread};

    thread_local! {
        /// Calls to `tidy` on this thread.
        pub(crate) static REQUESTS: Cell<usize> = const { Cell::new(0) };
    }

    #[test]
    fn memory_goes_back_once_after_the_last_request() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut tidy = Tidy::default();
        // Nothing wakes the worker or reads the time of the input unless someone asked.
        assert_eq!(tidy.due(|| unreachable!()), None);
        for ms in [0, 300, 900] {
            tidy.ask(at(ms));
        }
        assert_eq!(tidy.due(|| None), Some(at(1900)));
        // It never runs while the user types.
        assert_eq!(tidy.due(|| Some(at(0))), Some(at(2000)));
        assert_eq!(tidy.due(|| Some(at(1800))), Some(at(3800)));
        tidy.done(at(3800));
        assert_eq!(tidy.due(|| unreachable!()), None);
        // The next one keeps its distance, but it is never dropped.
        tidy.ask(at(4000));
        assert_eq!(tidy.due(|| Some(at(3900))), Some(at(8800)));
        tidy.ask(at(8700));
        assert_eq!(tidy.due(|| Some(at(3900))), Some(at(9700)));
    }

    #[test]
    fn tabs_that_keep_going_quiet_do_not_put_it_off_forever() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut tidy = Tidy::default();
        for ms in (500..=20_500).step_by(800) {
            tidy.ask(at(ms));
        }
        assert_eq!(tidy.due(|| None), Some(at(10_500)));
        // Typing still comes first.
        assert_eq!(tidy.due(|| Some(at(20_400))), Some(at(22_400)));
        // The limit counts from the first request after a run.
        tidy.done(at(22_400));
        for ms in (22_500..=40_000).step_by(800) {
            tidy.ask(at(ms));
        }
        assert_eq!(tidy.due(|| None), Some(at(32_500)));
    }

    #[test]
    fn the_worker_returns_memory_after_the_blocks_and_then_only_waits() {
        let (tx, rx) = mpsc::channel();
        let (ran, runs) = mpsc::channel();
        // The user keeps typing for a while.
        let start = Instant::now();
        let typing = Duration::from_millis(300);
        let last_input = move || Some(start + start.elapsed().min(typing));
        let worker = thread::spawn(move || {
            run(&rx, last_input, || ran.send(Instant::now()).unwrap());
        });
        let (reply, results) = mpsc::channel();
        let local = Arc::new(AtomicUsize::new(0));
        // Hand over the blocks here instead of compressing them while feeding.
        let config = HistoryConfig {
            max_pending: usize::MAX,
            ..Default::default()
        };
        let mut term = Terminal::new(40, 5, config);
        term.feed(&b"0123456789\r\n".repeat(30_000));
        for _ in 0..3 {
            tx.send(Message::Tidy).unwrap();
        }
        let mut blocks = 0;
        while let Some(job) = term.history_mut().next_compress_job() {
            let ticket = loop {
                // Other tests use the same limit.
                match Ticket::reserve(&local, job.bytes(), usize::MAX) {
                    Some(ticket) => break ticket,
                    None => thread::yield_now(),
                }
            };
            let wake: Weak<Wake> = Weak::<fn()>::new();
            let work = Work {
                job,
                ticket,
                reply: reply.clone(),
                wake,
            };
            tx.send(Message::Compress(work)).unwrap();
            blocks += 1;
        }
        assert!(blocks > 0);
        let returned = runs.recv_timeout(Duration::from_secs(60)).unwrap();
        assert!(returned >= start + typing + Tidy::PAUSE);
        assert_eq!(results.try_iter().count(), blocks);
        drop(tx);
        worker.join().unwrap();
        assert_eq!(runs.try_iter().count(), 0);
        #[cfg(windows)]
        assert!(return_memory());
    }

    #[test]
    fn quiet_terminals_wait_while_many_blocks_are_outstanding() {
        let wake: Arc<Wake> = Arc::new(|| {});
        let limit = Duration::from_secs(60);
        let start = Instant::now();
        // In the smaller history, a single block is over the limit of its queue.
        for budget in [16 << 20, 1 << 20] {
            let mut term = Terminal::new(120, 40, HistoryConfig::with_budget(budget));
            enable(&mut term, &wake);
            // Two closed blocks stay as they are while output continues.
            let line = b"0123456789abcdefghijklmnop\r\n";
            while term.history().stats().sealed_blocks < 2 {
                term.feed(line);
            }
            let local = Arc::new(AtomicUsize::new(0));
            let held = loop {
                if let Some(ticket) = Ticket::reserve(&local, IDLE_LIMIT, IDLE_LIMIT) {
                    break ticket;
                }
                assert!(start.elapsed() < limit);
                thread::yield_now();
            };
            assert!(term.history_mut().compress_idle());
            assert_eq!(term.history().pending_bytes(), 0);
            drop(held);
            // Other tests share the worker, so there may be no room right away.
            while term.history_mut().compress_idle() || term.history().memory().raw_blocks != 0 {
                term.history_mut().install_ready();
                assert!(start.elapsed() < limit);
                thread::yield_now();
            }
            assert_eq!(term.history().stats().compressed_inline, 0);
        }
    }

    #[test]
    fn twenty_terminals_share_one_worker_and_bound_uncollected_results() {
        let (sent, received) = mpsc::channel();
        let wake: Arc<Wake> = Arc::new(move || {
            let _ = sent.send(thread::current().id());
        });
        let mut terms: Vec<_> = (0..20)
            .map(|_| {
                let mut term = Terminal::new(120, 40, Default::default());
                enable(&mut term, &wake);
                term
            })
            .collect();
        // A paused UI retains the tickets even after compression completes.
        let mut held = Vec::new();
        for _ in 0..20 {
            let local = Arc::new(AtomicUsize::new(0));
            if let Some(ticket) = Ticket::reserve(&local, LOCAL_LIMIT, LOCAL_LIMIT) {
                assert!(Ticket::reserve(&local, 1, LOCAL_LIMIT).is_none());
                held.push(ticket);
            }
        }
        assert!(!held.is_empty() && held.len() <= GLOBAL_LIMIT / LOCAL_LIMIT);
        assert!(PENDING.load(Relaxed) <= GLOBAL_LIMIT);
        drop(held);

        let data = b"0123456789abcdefghijklmnop\r\n".repeat(2048);
        for _ in 0..8 {
            for term in &mut terms {
                term.feed(&data);
                assert!(term.history().pending_bytes() <= LOCAL_LIMIT);
                assert!(PENDING.load(Relaxed) <= GLOBAL_LIMIT);
            }
        }
        // Discard one history and reuse a tab index while results may be in flight.
        terms[0].history_mut().clear();
        terms[1] = Terminal::new(120, 40, Default::default());
        enable(&mut terms[1], &wake);
        terms[1].feed(b"replacement");
        let limit = Duration::from_secs(10);
        let start = Instant::now();
        let worker = received.recv_timeout(limit).unwrap();
        assert_ne!(worker, thread::current().id());
        loop {
            let mut pending = false;
            for term in &mut terms {
                let h = term.history_mut();
                h.install_ready();
                pending |= h.pending_bytes() != 0;
                assert!(h.total_bytes() <= h.config().budget_bytes);
            }
            if !pending {
                break;
            }
            assert!(start.elapsed() < limit);
            assert_eq!(received.recv_timeout(limit).unwrap(), worker);
        }
        assert!(received.try_iter().all(|id| id == worker));
        assert_eq!(terms[0].history().line_count(), 0);
        assert_eq!(terms[1].row_text(0), "replacement");
        let expected = terms[2].history().debug_checksum();
        for t in &terms[2..] {
            let h = t.history();
            assert_eq!(h.stats().compressed_blocks + 2, h.stats().sealed_blocks);
            assert_eq!(h.debug_checksum(), expected);
        }
    }
}
