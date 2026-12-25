//! A PTY returns about 1 KiB per read. Collect that into large batches.
use super::{BATCH, Outbox};
use std::{
    io::{self, Read},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    time::{Duration, Instant},
};

const REFILL_RETRIES: usize = 32;

pub(super) struct Reader {
    // On the heap, so that only the pages in use take up memory.
    buf: Box<[u8]>,
    single: bool,
    drain: bool,
    retry: bool,
    discard: bool,
}

impl Reader {
    pub(super) fn new() -> Self {
        #[cfg(feature = "measure-ui")]
        let (mode, discard) = (
            crate::measure::pipeline::read_mode(),
            crate::measure::pipeline::is("discard"),
        );
        #[cfg(not(feature = "measure-ui"))]
        let (mode, discard) = ("native", false);
        if mode == "native" {
            // SAFETY: only changes the current thread. Failure leaves its inherited QoS.
            unsafe {
                libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INITIATED, 0);
            }
        }
        Self {
            buf: vec![0; BATCH].into(),
            single: mode == "single",
            drain: mode == "drain",
            retry: matches!(mode, "retry" | "native"),
            discard,
        }
    }

    /// Read a batch of at most `limit` bytes. `None` means that no more will come.
    ///
    /// `refill` gives a program that keeps writing the time to do so. The batch ends early
    /// once input for any tab is waiting.
    pub(super) fn read(
        &mut self,
        terminal: &mut impl Read,
        output: &mut Outbox,
        limit: usize,
        refill: bool,
        signaled: &AtomicBool,
    ) -> io::Result<Option<usize>> {
        let start = Instant::now();
        let mut total = 0;
        let mut used = 0;
        let mut retries = 0;
        let mut eof = false;
        let mut failure = None;
        let mut reads = 0;
        let cap = limit.min(self.buf.len());
        while total < cap && reads < 64 {
            match terminal.read(&mut self.buf[used..used + cap - total]) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(n) => {
                    #[cfg(feature = "measure-ui")]
                    if crate::measure::pipeline::active() {
                        crate::measure::pipeline::record_read(n);
                    }
                    retries = 0;
                    reads += 1;
                    used += n;
                    total += n;
                    if self.single {
                        break;
                    }
                    if self.drain {
                        self.send(output, used);
                        used = 0;
                        if output.full {
                            break;
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if !(self.retry && refill)
                        || total < 1024
                        || (used != 0 && used < 1024)
                        || retries == REFILL_RETRIES
                    {
                        break;
                    }
                    // Give an idle UI the first chunk before retrying. Once we
                    // have sent it (used < total), combine the remaining reads.
                    if used == total && output.starving() {
                        self.send(output, used);
                        used = 0;
                    }
                    retries += 1;
                }
                Err(e) => {
                    if e.raw_os_error() != Some(libc::EIO) {
                        failure = Some(e);
                    }
                    eof = true;
                    break;
                }
            }
            if start.elapsed() >= Duration::from_micros(250) || signaled.load(Relaxed) {
                break;
            }
        }
        // Deliver the partial batch before reporting EOF, including EIO on hangup.
        if used != 0 {
            self.send(output, used);
        }
        if let Some(e) = failure {
            return Err(e);
        }
        Ok((!eof).then_some(total))
    }

    fn send(&self, output: &mut Outbox, n: usize) {
        if !self.discard {
            output.receive(&self.buf[..n]);
        }
    }
}
