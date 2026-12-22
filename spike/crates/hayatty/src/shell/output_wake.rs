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
const BATCH: u8 = 8;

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
    remaining: u8,
    prefix: Prefix,
}

impl Reader {
    pub(super) fn new(sink: Sink, timer: Option<Arc<Timer>>) -> Self {
        Self {
            sink,
            timer,
            last: None,
            remaining: 0,
            prefix: Prefix::Text,
        }
    }
}

// 応答が要り得る制御列の途中かだけを覚える。パラメーターの解釈は端末側に任せる。
#[derive(Clone, Copy)]
enum Prefix {
    Text,
    Escape,
    Csi,
    Private,
    Unknown,
}

impl Prefix {
    fn urgent(&mut self, bytes: &[u8]) -> bool {
        use Prefix::*;
        if bytes.len() > 1024 {
            // 大きな読み取りは走査しない。続きは ESC 直後と CSI の途中の両方を考慮する。
            *self = Unknown;
            return true;
        }
        // 即時通知する場合も、末尾に別の問い合わせの先頭があり得る。
        let mut wake = bytes.len() <= 16;
        let mut rest = bytes.iter().copied();
        loop {
            let next = if matches!(self, Text) {
                rest.find(|b| matches!(b, 7 | 0x1b))
            } else {
                rest.next()
            };
            let Some(b) = next else { break };
            *self = match (*self, b) {
                (_, 0x1b) => Escape,
                (_, 7) => {
                    wake = true;
                    *self
                }
                (_, 0x18 | 0x1a) => Text,
                (_, 0..=0x1f | 0x7f) => *self,
                (Text, _) => Text,
                (Escape | Unknown, b'[') => Csi,
                (Escape | Unknown, b'Z' | b'\\') => {
                    wake = true;
                    Text
                }
                (Escape, _) => Text,
                (_, b'?') => Private,
                (_, 0x20..=0x3f) => *self,
                (prefix, _) => {
                    // 通常の m は色や書式の指定。?4m などの問い合わせだけを急ぐ。
                    wake |= matches!(b, b'n' | b'c' | b't' | b'p' | b'u' | b'q')
                        || (b == b'm' && matches!(prefix, Private | Unknown));
                    Text
                }
            };
        }
        wake || !matches!(self, Text)
    }
}

impl OutputSink for Reader {
    fn data(&mut self, _: i64, bytes: &[u8]) {
        // 満杯のキューでは通知用のクロージャが呼ばれない。その場合も続きの判定を保つ。
        let urgent = self.timer.is_none() || self.prefix.urgent(bytes);
        let sink = &self.sink;
        sink.bytes_with(bytes, || {
            if let Some(timer) = &self.timer
                && self.remaining != 0
                && !urgent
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
    fn batch_resets_and_hexadecimal_text() {
        let mut prefix = Prefix::Text;
        for bytes in [
            b"\x1b[32mnormal progress\x1b[m".as_slice(),
            b"\x1b[32mnormal progress\x1b[0m",
            b"3cd0f9c2bfc03878ad3c55cacf20941a23eaaff5",
            b"c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0",
            b"abcdef1234567890 4m 0n 1t 2q 3c 4p 5u",
        ] {
            assert!(!prefix.urgent(bytes), "{bytes:?}");
        }
    }

    #[test]
    fn prioritize_short_echoes_queries_and_large_reads() {
        assert!(Prefix::Text.urgent("入力".as_bytes()));
        assert!(Prefix::Text.urgent(&[b'x'; 1025]));
        for query in [
            b"\x1b[5n".as_slice(),
            b"\x1b[6n",
            b"\x1b[?6n",
            b"\x1b[18t",
            b"\x1b[c",
            b"\x1b[>0c",
            b"\x1b[?4m",
            b"\x1b[?2026$p",
            b"\x1b[?u",
            b"\x1b[>q",
            b"\x1bZ",
            b"\x1b]10;?\x07",
            b"\x1bP$qm\x1b\\",
        ] {
            for cut in 0..query.len() {
                for len in [0, 48, 1025] {
                    let mut prefix = Prefix::Text;
                    let mut first = vec![b'x'; len];
                    first.extend_from_slice(&query[..cut]);
                    prefix.urgent(&first);
                    let rest = [&query[cut..], b"some long output after"].concat();
                    assert!(prefix.urgent(&rest), "{query:?} at {cut} after {len}");
                }
            }
            let mut prefix = Prefix::Text;
            for b in &query[..query.len() - 1] {
                assert!(prefix.urgent(std::slice::from_ref(b)));
            }
            assert!(
                prefix.urgent(&[&query[query.len() - 1..], b"some long output after"].concat())
            );
        }
    }

    #[test]
    fn track_partial_queries_even_when_the_read_needs_an_immediate_wake() {
        let mut prefix = Prefix::Text;
        assert!(prefix.urgent(b"some long output first \x1b["));
        assert!(prefix.urgent(b"3c and a long line of text"));
        assert!(!prefix.urgent(b"3c and a long line of text"));
        assert!(prefix.urgent(b"\x1b[c first query, second \x1b[?"));
        assert!(prefix.urgent(b"4"));
        assert!(prefix.urgent(b"m and a long line of text"));
        assert!(!prefix.urgent(b"m and a long line of text"));
    }

    #[test]
    fn batch_eight_reads_but_wake_for_queries_and_input() {
        let (tx, rx) = mpsc::channel();
        let (output, data) = mpsc::sync_channel(1);
        let wake: Wake = Arc::new(move || tx.send(()).unwrap());
        let timer = Timer::new(wake.clone()).unwrap();
        let mut reader = Box::new(Reader::new(Sink { output, wake }, Some(timer.clone())));
        // タイマーを消費するスレッドは起動せず、経過時間の判定を 0 に固定する。
        let mut read = |bytes: &[u8]| {
            reader.last = Some(Instant::now() + Duration::from_secs(60));
            reader.data(0, bytes);
            assert!(data.try_recv().is_ok());
            rx.try_recv().is_ok()
        };
        let line = b"\x1b[31mabc3c0123456789\x1b[m";
        for n in 0..=8 {
            assert_eq!(read(line), n == 0 || n == 8);
        }
        assert!(read(b"some long output first \x1b[?"));
        assert!(read(b"4m some long output after"));
        assert!(read(b"x"));
        assert!(!read(line));
        timer.begin_input();
        rx.try_recv().unwrap();
        assert!(read(line));
        timer.end_input();
        assert!(read(line));
        assert!(!read(line));
        reader.end(0);
        rx.try_recv().unwrap();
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
