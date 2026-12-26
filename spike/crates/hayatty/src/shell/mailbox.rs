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
    /// Input of the user that the I/O thread has not started to write.
    #[cfg(windows)]
    unwritten: usize,
    /// Bytes to take that had arrived, here or in the pipe, before the last such input was
    /// written. They cannot be the answer.
    #[cfg(windows)]
    older: usize,
}

pub(super) struct Taken {
    pub(super) event: Output,
    /// It may contain the answer to the last input.
    #[cfg(windows)]
    pub(super) answer: bool,
    /// Reading can go on.
    pub(super) resume: bool,
    /// Something is left, be it output or the end.
    #[cfg(any(windows, test))]
    pub(super) more: bool,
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

    /// Return whether the tab has just been selected.
    pub(super) fn set_foreground(&self, foreground: bool) -> bool {
        // Only the UI changes it, and most drains leave it as it is.
        let changed = self.foreground() != foreground;
        if changed {
            self.foreground.store(foreground, Relaxed);
        }
        changed && foreground
    }

    /// The user sends input. Every call is followed by one to [`Self::writing`] or
    /// [`Self::dropped`].
    #[cfg(windows)]
    pub(super) fn sent(&self) {
        self.lock().unwritten += 1;
    }

    /// The I/O thread is about to write the input. `unread` bytes of output are in the pipe.
    #[cfg(windows)]
    pub(super) fn writing(&self, unread: usize) {
        let mut queue = self.lock();
        queue.unwritten = queue.unwritten.saturating_sub(1);
        queue.older = queue.bytes + unread;
    }

    /// The program will not get the input.
    #[cfg(windows)]
    pub(super) fn dropped(&self) {
        let mut queue = self.lock();
        queue.unwritten = queue.unwritten.saturating_sub(1);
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

    /// The next event.
    pub(super) fn take(&self) -> Option<Taken> {
        let mut queue = self.lock();
        let event = queue.events.pop_front();
        #[cfg(target_os = "macos")]
        if event.is_none() {
            // Under the same lock as `claim`, so an event that arrives now is announced.
            queue.notified = false;
        }
        let event = event?;
        let len = match &event {
            Output::Data(bytes) => bytes.as_slice().len(),
            _ => 0,
        };
        queue.bytes -= len;
        #[cfg(windows)]
        let answer = queue.unwritten == 0 && queue.older < len;
        #[cfg(windows)]
        {
            queue.older = queue.older.saturating_sub(len);
        }
        let resume = queue.full && queue.bytes <= self.limit() / 2;
        queue.full &= !resume;
        Some(Taken {
            event,
            #[cfg(windows)]
            answer,
            resume,
            #[cfg(any(windows, test))]
            more: !queue.events.is_empty(),
        })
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

    /// The bytes, and whether something is left.
    fn data(taken: Option<Taken>) -> (Vec<u8>, bool) {
        match taken {
            Some(Taken {
                event: Output::Data(bytes),
                resume: false,
                more,
                ..
            }) => (bytes.as_slice().to_vec(), more),
            _ => panic!("output is missing"),
        }
    }

    #[test]
    fn short_reads_stay_inline_until_the_combined_bytes_no_longer_fit() {
        let input: Vec<u8> = (0..=255).rev().collect();
        for foreground in [true, false] {
            let mailbox = Mailbox::new(foreground);
            for total in [14, 15, 16] {
                for split in 1..total {
                    assert!(!mailbox.push(&input[..split]));
                    assert!(!mailbox.push(&input[split..total]));
                    let taken = mailbox.take().unwrap();
                    let Output::Data(bytes) = taken.event else {
                        panic!("output is missing")
                    };
                    assert_eq!(bytes.as_slice(), &input[..total]);
                    assert_eq!(matches!(bytes, PtyBytes::Inline { .. }), total <= 15);
                    assert!(!taken.more && !taken.resume);
                }
            }
            for byte in input.chunks(1) {
                assert!(!mailbox.push(byte));
            }
            assert_eq!(data(mailbox.take()), (input.clone(), false));
            assert_eq!(mailbox.lock().bytes, 0);
        }
    }

    #[test]
    fn only_reads_up_to_eight_kib_join_the_previous_piece() {
        for foreground in [true, false] {
            let mailbox = Mailbox::new(foreground);
            let bytes = vec![b'x'; 8 * 1024 + 1];
            mailbox.push(b"a");
            mailbox.push(&bytes[..8 * 1024]);
            mailbox.send(Output::End("Exit 0".into()));
            mailbox.push(b"b");
            mailbox.push(&bytes);

            let (joined, more) = data(mailbox.take());
            assert!(more);
            assert_eq!(joined[0], b'a');
            assert_eq!(&joined[1..], &bytes[..8 * 1024]);
            assert!(matches!(mailbox.take().unwrap().event, Output::End(_)));
            assert_eq!(data(mailbox.take()), (b"b".into(), true));
            assert_eq!(data(mailbox.take()), (bytes, false));
            assert_eq!(mailbox.lock().bytes, 0);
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
            let mut more = true;
            while more {
                let taken = mailbox.take().unwrap();
                let Output::Data(piece) = taken.event else {
                    panic!("output is missing")
                };
                assert!(piece.as_slice().len() <= longest);
                raw.extend_from_slice(piece.as_slice());
                pieces += 1;
                more = taken.more;
            }
            assert!(mailbox.take().is_none());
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
        // The end counts as something that is left.
        assert_eq!(data(mailbox.take()), (b"first".into(), true));
        let end = mailbox.take().unwrap();
        assert!(matches!(end.event, Output::End(_)) && !end.resume && end.more);
        assert_eq!(data(mailbox.take()), (b"second".into(), false));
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
            let resumed: Vec<_> = std::iter::from_fn(|| match mailbox.take()? {
                taken if matches!(taken.event, Output::Data(_)) => Some(taken.resume),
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
        let left = std::iter::from_fn(|| mailbox.take().map(|taken| taken.resume))
            .position(|resume| resume)
            .unwrap();
        assert_eq!(FOREGROUND - (left + 1) * SELECTED, BACKGROUND / 2);
    }

    #[cfg(windows)]
    #[test]
    fn output_from_before_the_last_input_is_not_the_answer() {
        let mailbox = Mailbox::new(true);
        let answer = || mailbox.take().map(|taken| taken.answer);
        mailbox.push(b"before any input");
        assert_eq!(answer(), Some(true));
        for _ in 0..2 {
            mailbox.push(b"waiting");
            mailbox.sent();
            assert_eq!(answer(), Some(false));
            mailbox.push(b"not written yet");
            assert_eq!(answer(), Some(false));
            // Some of it is here and some in the pipe. It is read in other pieces.
            mailbox.push(b"here");
            mailbox.writing(7);
            assert_eq!(answer(), Some(false));
            mailbox.push(b"pip");
            assert_eq!(answer(), Some(false));
            mailbox.push(b"edxy");
            assert_eq!(answer(), Some(false));
            mailbox.push(b"echo");
            assert_eq!(answer(), Some(true));
            // A piece can hold the end of the older output and the answer.
            mailbox.push(b"old");
            mailbox.sent();
            mailbox.writing(2);
            mailbox.push(b"erecho");
            assert_eq!(answer(), Some(true));
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_answer_is_behind_all_older_pieces() {
        let mailbox = Mailbox::new(true);
        for _ in 0..3 {
            mailbox.push(&[b'x'; PIECE]);
        }
        mailbox.sent();
        mailbox.writing(0);
        mailbox.push(b"echo");
        let answers = std::iter::from_fn(|| mailbox.take().map(|taken| taken.answer));
        assert_eq!(answers.collect::<Vec<_>>(), [false, false, false, true]);
    }

    #[cfg(windows)]
    #[test]
    fn only_the_last_input_counts_even_if_an_earlier_one_was_written_or_dropped() {
        let mailbox = Mailbox::new(true);
        let answer = || {
            mailbox.push(b"output");
            mailbox.take().unwrap().answer
        };
        for drop_first in [true, false] {
            for drop_last in [true, false] {
                let end = |dropped| match dropped {
                    true => mailbox.dropped(),
                    false => mailbox.writing(0),
                };
                mailbox.sent();
                mailbox.sent();
                assert!(!answer());
                end(drop_first);
                assert!(!answer());
                end(drop_last);
                assert!(answer());
            }
        }
        // Something was written that nobody had announced.
        mailbox.writing(0);
        assert!(answer());
    }

    #[test]
    fn only_a_tab_that_has_just_been_selected_is_reported() {
        let mailbox = Mailbox::new(true);
        for (foreground, selected) in [(true, false), (false, false), (true, true), (true, false)] {
            assert_eq!(mailbox.set_foreground(foreground), selected);
            assert_eq!(mailbox.foreground(), foreground);
        }
    }
}
