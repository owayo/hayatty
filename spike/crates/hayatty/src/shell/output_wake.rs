//! ConPTY delivers small writes one by one. Queue every read immediately, but let one timer
//! shared by all tabs wake the UI for the tail of a burst. Until then the pipe collects the
//! output, so that nobody wakes up for each write.
use super::query::{Prefix, Seen};
use hayatty_pty::hub::Flush;
use std::time::{Duration, Instant};

/// The shortest time between two wakes for the selected tab.
const FOREGROUND: Duration = Duration::from_micros(400);
/// Only the header of a background tab is visible. Collect its output for almost a frame at
/// 60 Hz, so that many busy tabs together wake the UI about 60 times a second.
const BACKGROUND: Duration = Duration::from_millis(16);
/// A pipe would be half full after this program had printed for [`BACKGROUND`]. Read it more
/// often, but still not once for each write.
const BUSY: Duration = Duration::from_millis(4);
/// Shells send an echo in several parts. They hide the cursor first, for example.
const ECHO_READS: u8 = 8;
/// Some programs answer a key much later or not at all.
const ECHO_TIME: Duration = Duration::from_millis(34);
/// Half of what a pipe holds. A program that prints this much while nobody reads would soon have
/// to wait.
const BULK: usize = 32 * 1024;

#[derive(Default)]
pub(super) struct Wakes {
    /// When the UI was told about output.
    last: Option<Instant>,
    /// Reads left that may be part of an echo, and when they stop being one.
    echo: Option<(u8, Instant)>,
    /// What arrives while the tab waits, and during the shorter wait of a busy background tab.
    volume: Volume,
    busy: Volume,
    prefix: Prefix,
}

impl Wakes {
    /// The next reads may echo this input.
    pub(super) fn typed(&mut self, now: Instant) {
        self.echo = Some((ECHO_READS, now + ECHO_TIME));
    }

    /// The UI is about to take everything that was read.
    pub(super) fn woken(&mut self, now: Instant) {
        self.last = Some(now);
    }

    /// How long this read can wait for more output. `None` wakes the UI at once.
    pub(super) fn delay(&mut self, bytes: &[u8], foreground: bool, now: Instant) -> Option<Flush> {
        // Keep track of split sequences and the volume even when something else decides.
        let seen = self.prefix.scan(bytes);
        let usual = if foreground { FOREGROUND } else { BACKGROUND };
        let mut bulk = self.volume.add(bytes.len(), usual, now);
        let busy = self.busy.add(bytes.len(), BUSY, now);
        let at = if foreground {
            let echo = self.echoes(now);
            let next = self.last.map(|last| last + FOREGROUND);
            next.filter(|&at| at > now && !echo)
        } else if bulk {
            bulk = busy;
            Some(now + BUSY)
        } else {
            Some(now + BACKGROUND)
        };
        // A program is waiting for the answer to a query.
        at.filter(|_| seen != Seen::Query).map(|at| Flush {
            at,
            // The next read may complete a query.
            rest: !(bulk || seen == Seen::Unfinished),
        })
    }

    /// Whether this read may be part of an echo.
    fn echoes(&mut self, now: Instant) -> bool {
        match &mut self.echo {
            Some((left, end)) if *left > 0 && now < *end => {
                *left -= 1;
                true
            }
            _ => false,
        }
    }
}

/// How much arrives in windows of a fixed length, no matter when the UI wakes.
#[derive(Default)]
struct Volume {
    start: Option<Instant>,
    bytes: usize,
    /// The previous window was full.
    flowing: bool,
}

impl Volume {
    /// Add a read. Return whether to go on reading without a rest.
    fn add(&mut self, bytes: usize, window: Duration, now: Instant) -> bool {
        let age = self
            .start
            .map_or(Duration::MAX, |start| now.duration_since(start));
        if age >= window {
            self.flowing = self.bytes >= BULK && age < 2 * window;
            self.start = Some(now);
            self.bytes = 0;
        }
        self.bytes += bytes;
        self.flowing || self.bytes >= BULK
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &[u8] = b"\x1b[31mabc3c0123456789\x1b[m";

    #[test]
    fn a_read_that_ends_inside_a_sequence_waits_but_does_not_rest() {
        for foreground in [true, false] {
            let mut wakes = Wakes::default();
            // Right after a wake, so that the selected tab waits, too.
            let mut rests = |bytes: &[u8]| {
                let now = Instant::now();
                wakes.woken(now);
                wakes.delay(bytes, foreground, now).map(|flush| flush.rest)
            };
            assert_eq!(rests(b"some long output first \x1b["), Some(false));
            assert_eq!(rests(b"3c and a long line of text"), None);
            assert_eq!(rests(b"3c and a long line of text"), Some(true));
            assert_eq!(rests(b"\x1b[c first query, second \x1b[?"), None);
            assert_eq!(rests(b"4"), Some(false));
            assert_eq!(rests(b"m and a long line of text"), None);
            assert_eq!(rests(b"m and a long line of text"), Some(true));
            // Too long to look at. Medium output would never rest if it counted as unfinished.
            assert_eq!(rests(&[b'x'; 1025]), Some(true));
            assert_eq!(rests(b"31"), Some(false));
        }
    }

    #[test]
    fn foreground_wakes_keep_their_distance_from_the_previous_one() {
        const US: Duration = Duration::from_micros(1);
        let mut wakes = Wakes::default();
        let start = Instant::now();
        // The first read, and the first after a pause, are shown at once.
        assert_eq!(wakes.delay(b"x", true, start), None);
        wakes.woken(start);
        let flush = Some(Flush {
            at: start + FOREGROUND,
            rest: true,
        });
        for (bytes, us) in [(LINE, 0), (b"x", 1), (LINE, 28), (b"", 399)] {
            assert_eq!(wakes.delay(bytes, true, start + us * US), flush, "{us}");
        }
        assert_eq!(wakes.delay(LINE, true, start + FOREGROUND), None);
        // A wake at the deadline counts, too.
        let late = start + 2 * FOREGROUND;
        wakes.woken(late);
        let flush = wakes.delay(LINE, true, late + 10 * US).unwrap();
        assert_eq!(flush.at, late + FOREGROUND);
    }

    #[test]
    fn an_echo_may_take_eight_reads_within_two_frames() {
        let mut wakes = Wakes::default();
        let now = Instant::now();
        wakes.woken(now);
        wakes.typed(now);
        for _ in 0..ECHO_READS {
            assert_eq!(wakes.delay(LINE, true, now), None);
        }
        assert!(wakes.delay(LINE, true, now).is_some());
        // The next key starts anew. A program that does not answer ends the window in time.
        wakes.typed(now);
        let end = now + ECHO_TIME;
        wakes.woken(end);
        assert_eq!(wakes.delay(b"x", true, end - FOREGROUND), None);
        assert!(wakes.delay(b"x", true, end).is_some());
        // Nobody sees the echo of a background tab.
        wakes.typed(now);
        assert!(wakes.delay(b"x", false, now).is_some());
    }

    #[test]
    fn background_output_waits_together_unless_a_program_needs_a_reply() {
        let mut wakes = Wakes::default();
        let now = Instant::now();
        for (bytes, rest) in [
            (b"x".as_slice(), true),
            (LINE, true),
            (&[b'x'; 4096], true),
            (b"\x1b[?2026h", true),
            (b"\x1b[?", false),
        ] {
            let at = now + BACKGROUND;
            assert_eq!(wakes.delay(bytes, false, now), Some(Flush { at, rest }));
        }
        // The rest of a query that started in the previous read.
        assert_eq!(wakes.delay(b"6n", false, now), None);
    }

    #[test]
    fn a_busy_background_tab_waits_for_a_shorter_time() {
        let mut wakes = Wakes::default();
        let start = Instant::now();
        let waits: Vec<_> = (0..12)
            .map(|n| {
                let now = start + BUSY * n;
                let flush = wakes.delay(&[b'x'; BULK / 4], false, now).unwrap();
                assert!(flush.rest);
                flush.at - now
            })
            .collect();
        // The first window fills up with its last read, and the next ones stay full.
        assert_eq!(waits[..3], [BACKGROUND; 3]);
        assert_eq!(waits[3..], [BUSY; 9]);
    }

    #[test]
    fn a_flood_is_read_without_a_rest_until_a_window_is_not_full() {
        for (foreground, window) in [(true, FOREGROUND), (false, BUSY)] {
            let start = Instant::now();
            // The windows since the start, and what arrives in the middle of each. Wakes, such as
            // the ones for queries, do not start a new window.
            let rests = |reads: &[(u32, usize)]| {
                let mut wakes = Wakes::default();
                let read = |&(n, len): &(u32, usize)| {
                    let now = start + window * n + window / 2;
                    wakes.woken(now);
                    wakes.delay(&vec![b'x'; len], foreground, now).unwrap().rest
                };
                reads.iter().map(read).collect::<Vec<_>>()
            };
            // One read that shows that the pipe was half full.
            assert_eq!(rests(&[(0, BULK - 1)]), [true]);
            assert_eq!(rests(&[(0, BULK), (1, 1), (2, 1)]), [false, false, true]);
            // Many small ones.
            let part = BULK / 4;
            let steady: Vec<_> = (0..4).flat_map(|n| [(n, part); 4]).collect();
            let mut expected = [false; 16];
            expected[..3].fill(true);
            assert_eq!(rests(&steady), expected);
            let slow: Vec<_> = (0..4).flat_map(|n| [(n, part); 3]).collect();
            assert_eq!(rests(&slow), [true; 12]);
            // The flood ended long ago.
            assert_eq!(rests(&[(0, BULK), (9, 1)]), [false, true]);
        }
    }
}
