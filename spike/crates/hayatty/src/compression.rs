//! Shared by the desktop app and the history-throughput benchmark.
use hayatty_vt::{
    Terminal,
    history::{CompressJob, Compressed, CompressionQueue},
};
use std::sync::{
    Arc, Mutex, OnceLock, Weak,
    atomic::{AtomicUsize, Ordering::Relaxed},
    mpsc::{self, Receiver, Sender},
};

const LOCAL_LIMIT: usize = 640 << 10;
pub const GLOBAL_LIMIT: usize = 8 << 20;
type Wake = dyn Fn() + Send + Sync;
static WORKER: OnceLock<Option<Sender<Work>>> = OnceLock::new();
static PENDING: AtomicUsize = AtomicUsize::new(0);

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

struct Work {
    job: CompressJob,
    ticket: Ticket,
    reply: Sender<(Compressed, Ticket)>,
    wake: Weak<Wake>,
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

impl CompressionQueue for Queue {
    fn submit(&mut self, job: CompressJob) -> Result<(), CompressJob> {
        let Some(worker) = WORKER.get_or_init(start) else {
            return Err(job);
        };
        let mailbox = self.mailbox.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel();
            Box::new(Mailbox {
                tx,
                rx: Mutex::new(rx),
                pending: Arc::default(),
            })
        });
        let Some(ticket) = Ticket::reserve(&mailbox.pending, job.bytes(), self.limit) else {
            return Err(job);
        };
        worker
            .send(Work {
                job,
                ticket,
                reply: mailbox.tx.clone(),
                wake: self.wake.0.clone(),
            })
            .map_err(|err| err.0.job)
    }

    fn try_recv(&mut self) -> Option<Compressed> {
        let mailbox = self.mailbox.as_mut()?;
        let (result, _ticket) = mailbox.rx.get_mut().unwrap().try_recv().ok()?;
        Some(result)
    }
}

fn start() -> Option<Sender<Work>> {
    let (tx, rx) = mpsc::channel::<Work>();
    std::thread::Builder::new()
        .name("history".into())
        .spawn(move || {
            let mut high = None;
            for work in rx {
                let busy = work.ticket.busy();
                if high != Some(busy) {
                    priority(busy);
                    high = Some(busy);
                }
                if work.reply.send((work.job.run(), work.ticket)).is_ok()
                    && let Some(wake) = work.wake.upgrade()
                {
                    wake();
                }
            }
        })
        .ok()?;
    Some(tx)
}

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
mod tests {
    use super::*;
    use std::{
        thread,
        time::{Duration, Instant},
    };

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
