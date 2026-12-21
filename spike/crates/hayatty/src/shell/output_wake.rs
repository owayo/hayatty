//! ConPTY delivers small writes one by one. Queue every read immediately, but
//! let the existing input worker wake the UI for the tail of a burst.
use super::{Sink, Wake};
use hayatty_pty::{OutputSink, OwnedHandle};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering::AcqRel},
    },
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer,
    TIMER_ALL_ACCESS,
};

const DELAY: Duration = Duration::from_micros(400);
const BATCH: usize = 8;

const IDLE: u8 = 0;
const ARMED: u8 = 1;
const WRITING: u8 = 2;
const ECHO: u8 = 3;

pub(super) struct Timer {
    pub(super) handle: OwnedHandle,
    state: AtomicU8,
    wake: Wake,
}

impl Timer {
    pub(super) fn new(wake: Wake) -> Option<Arc<Self>> {
        // SAFETY: unnamed, non-inheritable auto-reset timer. Take ownership once.
        let handle = unsafe {
            OwnedHandle::from_raw(CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            ))?
        };
        Some(Arc::new(Self {
            handle,
            state: AtomicU8::new(IDLE),
            wake,
        }))
    }

    // A blocking paste can keep the worker out of its wait loop. Flush before
    // the write and never depend on the timer during it or for the next echo.
    pub(super) fn begin_input(&self) {
        if self.state.swap(WRITING, AcqRel) == ARMED {
            (self.wake)();
        }
    }

    pub(super) fn end_input(&self) {
        self.state.store(ECHO, std::sync::atomic::Ordering::Release);
    }

    pub(super) fn expire(&self) {
        if self
            .state
            .compare_exchange(ARMED, IDLE, AcqRel, std::sync::atomic::Ordering::Relaxed)
            .is_ok()
        {
            (self.wake)();
        }
    }

    fn defer(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        // Publish the enqueue even when joining an already armed batch. A
        // simultaneous expiry either sees it or lets this read arm a new timer.
        match self.state.try_update(AcqRel, Relaxed, |state| match state {
            WRITING => None,
            ECHO => Some(IDLE),
            _ => Some(ARMED),
        }) {
            Ok(ARMED) => true,
            Ok(IDLE) => {
                let due = -(DELAY.as_nanos() as i64 / 100);
                // SAFETY: relative one-shot in 100 ns units, no callback or borrowed context.
                if unsafe {
                    SetWaitableTimer(self.handle.as_raw(), &due, 0, None, std::ptr::null(), 0)
                } != 0
                {
                    true
                } else {
                    let _ = self.state.compare_exchange(ARMED, IDLE, AcqRel, Relaxed);
                    false
                }
            }
            _ => false,
        }
    }
}

pub(super) struct Reader {
    sink: Sink,
    timer: Option<Arc<Timer>>,
    last: Option<Instant>,
    remaining: usize,
}

impl Reader {
    pub(super) fn new(sink: Sink, timer: Option<Arc<Timer>>) -> Self {
        Self {
            sink,
            timer,
            last: None,
            remaining: 0,
        }
    }
}

// Treat likely terminal queries as urgent, including a final byte separated
// from the introducer. False positives only produce an earlier wake.
fn urgent(bytes: &[u8]) -> bool {
    if !(17..=1024).contains(&bytes.len()) {
        return true;
    }
    // Status and position reports, device attributes, window reports, mode
    // queries and control strings. Avoid decoding VT on the reader thread.
    bytes.iter().enumerate().any(|(i, &b)| match b {
        7 | b'\\' | b'Z' => b == 7 || i == 0 || bytes[i - 1] == 27,
        b'n' | b'c' | b't' | b'p' | b'u' | b'q' | b'm' => {
            i == 0
                || matches!(bytes[i - 1], b'[' | b'?' | b'>' | b'$')
                || (b != b'm' && bytes[i - 1].is_ascii_digit())
                || (b == b'm' && bytes[..i].ends_with(b"?4"))
        }
        _ => false,
    })
}

impl OutputSink for Reader {
    fn data(&mut self, _: i64, bytes: &[u8]) {
        let sink = &self.sink;
        sink.bytes_with(bytes, || {
            if let Some(timer) = &self.timer
                && self.remaining != 0
                && !urgent(bytes)
                && self.last.is_some_and(|t| t.elapsed() < DELAY)
                && timer.defer()
            {
                self.remaining -= 1;
                return;
            }
            self.last = Some(Instant::now());
            self.remaining = BATCH - 1;
            (sink.wake)();
        });
    }

    fn end(self: Box<Self>, _: i64) {
        // The input worker may already be waiting for the reader to exit.
        (self.sink.wake)();
        #[cfg(feature = "measure-ui")]
        crate::measure::pipeline::reader_finished();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use windows_sys::Win32::{
        Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Threading::WaitForSingleObject,
    };

    #[test]
    fn one_shot_flushes_the_tail_and_yields_to_blocking_input() {
        let (tx, rx) = mpsc::channel();
        let timer = Timer::new(Arc::new(move || tx.send(()).unwrap())).unwrap();
        // SAFETY: the test holds the timer until the wait completes.
        let wait = |ms| unsafe { WaitForSingleObject(timer.handle.as_raw(), ms) };
        assert_eq!(wait(0), WAIT_TIMEOUT);
        assert!(timer.defer());
        assert!(timer.defer());
        assert_eq!(wait(2000), WAIT_OBJECT_0);
        timer.expire();
        rx.try_recv().unwrap();
        assert_eq!(wait(0), WAIT_TIMEOUT);
        assert!(timer.defer());
        timer.begin_input();
        rx.try_recv().unwrap();
        assert!(!timer.defer());
        timer.end_input();
        timer.expire(); // stale expiry must not swallow the first echo
        assert!(!timer.defer());
        assert!(timer.defer());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn prioritize_short_echoes_queries_and_large_reads() {
        assert!(urgent("入力".as_bytes()));
        assert!(urgent(&[b'x'; 1025]));
        assert!(!urgent(b"\x1b[32mnormal progress\x1b[0m"));
        for query in [
            b"\x1b[5n".as_slice(),
            b"\x1b[?6n",
            b"\x1b[18t",
            b"\x1b[c",
            b"\x1b[?4m",
        ] {
            assert!(urgent(&[b"some long output first ", query].concat()));
            assert!(urgent(
                &[&query[query.len() - 1..], b"some long output after"].concat()
            ));
        }
    }

    #[test]
    fn first_read_after_idle_and_eof_wake_even_with_a_partial_batch() {
        let (tx, rx) = mpsc::channel();
        let (output, data) = mpsc::sync_channel(4);
        let wake: Wake = Arc::new(move || tx.send(()).unwrap());
        let mut reader = Box::new(Reader::new(
            Sink {
                output,
                wake: wake.clone(),
            },
            Timer::new(wake),
        ));
        for _ in 0..2 {
            reader.data(0, &[b'x'; 40]);
            rx.try_recv().unwrap();
            assert!(data.try_recv().is_ok());
            reader.last = Some(Instant::now() - DELAY);
        }
        reader.end(0);
        rx.try_recv().unwrap();
    }
}
