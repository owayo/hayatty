//! Output of a terminal on its way to the tab. The I/O thread adds to it and the UI takes
//! from it. Its size is limited in bytes, so a tab that prints without a pause holds
//! little memory and never delays the UI for long.
use super::{Output, PtyBytes};
use std::{
    collections::VecDeque,
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};

/// The longest piece. The UI looks for input after each one.
const PIECE: usize = 16 * 1024;
/// The same for the selected tab.
#[cfg(windows)]
const SELECTED: usize = PIECE;
#[cfg(target_os = "macos")]
const SELECTED: usize = super::pty::BATCH;
/// Reads up to this size join the last piece.
const SHORT: usize = 8 * 1024;
/// Stop reading when this much is waiting. Go on when half of it is left.
#[cfg(windows)]
const FOREGROUND: usize = 256 * 1024;
#[cfg(target_os = "macos")]
const FOREGROUND: usize = super::pty::LIMIT;
const BACKGROUND: usize = 128 * 1024;

#[derive(Default)]
struct Queue {
    events: VecDeque<Output>,
    bytes: usize,
    /// Reading has stopped.
    full: bool,
    /// The UI knows that something is here. It takes events until none is left.
    #[cfg(target_os = "macos")]
    notified: bool,
}

pub(super) struct Mailbox {
    queue: Mutex<Queue>,
    /// Whether the tab is selected. The UI corrects it whenever it takes output.
    foreground: AtomicBool,
    #[cfg(any(test, feature = "measure-ui"))]
    arrived: std::sync::Condvar,
}

impl Mailbox {
    pub(super) fn new(foreground: bool) -> Self {
        Self {
            queue: Mutex::default(),
            foreground: AtomicBool::new(foreground),
            #[cfg(any(test, feature = "measure-ui"))]
            arrived: std::sync::Condvar::new(),
        }
    }

    pub(super) fn foreground(&self) -> bool {
        self.foreground.load(Relaxed)
    }

    pub(super) fn set_foreground(&self, foreground: bool) {
        self.foreground.store(foreground, Relaxed);
    }

    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn limit(&self) -> usize {
        if self.foreground() {
            FOREGROUND
        } else {
            BACKGROUND
        }
    }

    /// Add a read. Return whether reading must stop.
    pub(super) fn push(&self, bytes: &[u8]) -> bool {
        let mut full = false;
        let longest = if self.foreground() { SELECTED } else { PIECE };
        for piece in bytes.chunks(longest) {
            // Copy long pieces before taking the lock. Short ones join the last piece.
            let long = (piece.len() > SHORT).then(|| PtyBytes::copy(piece));
            let mut queue = self.lock();
            match (long, queue.events.back_mut()) {
                (None, Some(Output::Data(last)))
                    if last.as_slice().len() + piece.len() <= longest =>
                {
                    last.append(piece);
                }
                (long, _) => {
                    let data = long.unwrap_or_else(|| PtyBytes::copy(piece));
                    queue.events.push_back(Output::Data(data));
                }
            }
            queue.bytes += piece.len();
            queue.full = queue.bytes >= self.limit();
            full = queue.full;
        }
        self.announce();
        full
    }

    pub(super) fn send(&self, event: Output) {
        self.lock().events.push_back(event);
        self.announce();
    }

    /// How many more bytes fit.
    #[cfg(target_os = "macos")]
    pub(super) fn room(&self) -> usize {
        self.limit().saturating_sub(self.lock().bytes)
    }

    /// Whether the UI has to be told that something is here.
    #[cfg(target_os = "macos")]
    pub(super) fn claim(&self) -> bool {
        let mut queue = self.lock();
        !queue.events.is_empty() && !std::mem::replace(&mut queue.notified, true)
    }

    /// The next event, and whether reading can go on.
    pub(super) fn take(&self) -> Option<(Output, bool)> {
        let mut queue = self.lock();
        let event = queue.events.pop_front();
        #[cfg(target_os = "macos")]
        if event.is_none() {
            // Under the same lock as `claim`, so an event that arrives now is announced.
            queue.notified = false;
        }
        let event = event?;
        if let Output::Data(bytes) = &event {
            queue.bytes -= bytes.as_slice().len();
        }
        let resume = queue.full && queue.bytes <= self.limit() / 2;
        queue.full &= !resume;
        Some((event, resume))
    }

    fn announce(&self) {
        #[cfg(any(test, feature = "measure-ui"))]
        self.arrived.notify_one();
    }

    #[cfg(test)]
    pub(super) fn full(&self) -> bool {
        self.lock().full
    }

    #[cfg(any(test, feature = "measure-ui"))]
    pub(super) fn wait(&self, timeout: std::time::Duration) {
        let _ = self
            .arrived
            .wait_timeout_while(self.lock(), timeout, |queue| queue.events.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(event: Option<(Output, bool)>) -> (Vec<u8>, bool) {
        match event {
            Some((Output::Data(bytes), resume)) => (bytes.as_slice().to_vec(), resume),
            _ => panic!("output is missing"),
        }
    }

    #[test]
    fn small_reads_join_and_long_reads_are_split() {
        for (foreground, longest) in [(true, SELECTED), (false, PIECE)] {
            let mailbox = Mailbox::new(foreground);
            for part in [b"1234567890".as_slice(), b"abc", b"defgh"] {
                assert!(!mailbox.push(part));
            }
            assert_eq!(data(mailbox.take()), (b"1234567890abcdefgh".into(), false));
            assert!(mailbox.take().is_none());

            let long: Vec<u8> = (0..longest * 2 + 100).map(|n| n as u8).collect();
            mailbox.push(b"before");
            mailbox.push(&long);
            mailbox.push(b"after");
            let mut raw = Vec::new();
            let mut pieces = 0;
            while let Some((Output::Data(piece), _)) = mailbox.take() {
                assert!(piece.as_slice().len() <= longest);
                raw.extend_from_slice(piece.as_slice());
                pieces += 1;
            }
            assert_eq!(raw, [b"before".as_slice(), &long, b"after"].concat());
            assert_eq!(pieces, 4);
            assert_eq!(mailbox.lock().bytes, 0);
        }
    }

    #[test]
    fn other_events_keep_their_place() {
        let mailbox = Mailbox::new(true);
        mailbox.push(b"first");
        mailbox.send(Output::End("Exit 0".into()));
        mailbox.push(b"second");
        assert_eq!(data(mailbox.take()).0, b"first");
        assert!(matches!(mailbox.take(), Some((Output::End(_), false))));
        assert_eq!(data(mailbox.take()).0, b"second");
    }

    #[test]
    fn a_full_mailbox_stops_reading_until_half_is_left() {
        for (foreground, limit) in [(true, FOREGROUND), (false, BACKGROUND)] {
            let mailbox = Mailbox::new(foreground);
            let read = vec![b'x'; PIECE];
            for _ in 1..limit / PIECE {
                assert!(!mailbox.push(&read));
            }
            assert!(mailbox.push(&read));
            // The end still fits, and only one of the takes resumes reading.
            mailbox.send(Output::End("Exit 0".into()));
            let resumed: Vec<_> = std::iter::from_fn(|| match mailbox.take() {
                Some((Output::Data(_), resume)) => Some(resume),
                _ => None,
            })
            .collect();
            assert_eq!(resumed.len(), limit / PIECE);
            let half = limit / PIECE / 2;
            assert!(
                resumed
                    .iter()
                    .enumerate()
                    .all(|(n, &r)| r == (n + 1 == half))
            );
        }
    }

    #[test]
    fn a_tab_sent_to_the_background_resumes_at_the_smaller_limit() {
        let mailbox = Mailbox::new(true);
        assert!(mailbox.push(&vec![b'x'; FOREGROUND]));
        mailbox.set_foreground(false);
        let left = std::iter::from_fn(|| mailbox.take().map(|(_, resume)| resume))
            .position(|resume| resume)
            .unwrap();
        assert_eq!(FOREGROUND - (left + 1) * SELECTED, BACKGROUND / 2);
    }
}
