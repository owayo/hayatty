//! Compare echo shapes while the application redraws a spinner or a Braille graph.
use super::{PROMPT, distribution, samples, wait};
use crate::shell::{Input, Output};
use serde_json::{Value, json};
use std::{
    env,
    fmt::Write,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

const KEYS: usize = 60;
const PERIOD: Duration = Duration::from_millis(33);
const GAP: Duration = Duration::from_millis(1);
const KEY_INTERVAL: Duration = Duration::from_millis(50);
const GRAPH_COLS: usize = 76;
const GRAPH_ROWS: usize = 22;
const FRAMES: [&[u8]; 2] = [
    b"\x1b[?2026h\x1b7\x1b[2;1H-\x1b8\x1b[?2026l",
    b"\x1b[?2026h\x1b7\x1b[2;1H|\x1b8\x1b[?2026l",
];
const TITLES: [&[u8]; 2] = [b"\x1b]0;work 0\x07", b"\x1b]0;work 1\x07"];
const COMPLETE: &[u8] = b"\x1b[?2026hx\x1b[?2026l";
const TAIL: &[u8] = b"x\x1b[?2026l";
static SENT: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq)]
enum Background {
    Spinner,
    Braille,
}

fn background() -> Option<Background> {
    static MODE: OnceLock<Option<Background>> = OnceLock::new();
    *MODE.get_or_init(
        || match env::var("HAYATTY_MEASURE_ECHO_FRAMES").as_deref() {
            Ok("1") => Some(Background::Spinner),
            Ok("braille") => Some(Background::Braille),
            _ => None,
        },
    )
}

pub(super) fn enabled() -> bool {
    background().is_some()
}

// Save the prompt cursor and replace the graph in one synchronized update.
fn graph_frame(phase: usize) -> Vec<u8> {
    let mut frame = String::from("\x1b[?2026h\x1b7");
    let dots = ['⣿', '⣷', '⣯', '⣟'];
    for y in 0..GRAPH_ROWS {
        write!(frame, "\x1b[{};1H", y + 2).unwrap();
        for x in 0..GRAPH_COLS {
            let top = ((x + phase * 5) % 36).abs_diff(18) + 1;
            frame.push(if y < top {
                '⠀'
            } else {
                dots[(x + y + phase) % dots.len()]
            });
        }
    }
    frame.push_str("\x1b8\x1b[?2026l");
    frame.into_bytes()
}

pub(super) fn is_echo(bytes: &[u8]) -> bool {
    bytes == COMPLETE || bytes == TAIL || bytes == b"x"
}

pub(super) fn echo(input: Receiver<Input>, send: impl Fn(Output) -> bool) {
    let graph =
        (background() == Some(Background::Braille)).then(|| [graph_frame(0), graph_frame(1)]);
    let frames = graph
        .as_ref()
        .map_or(FRAMES, |pair| pair.each_ref().map(Vec::as_slice));
    if !send(Output::from_bytes(PROMPT)) {
        return;
    }
    let mut scene = b'C';
    let mut frame = 0;
    let mut title = 0;
    let mut next = Instant::now() + PERIOD;
    loop {
        // Keep a fixed deadline across keypresses. Serialize the two packets
        // with redraws so a spinner never releases a partially received echo.
        let bytes = match input.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                if !send(Output::from_bytes(frames[frame])) {
                    return;
                }
                SENT.fetch_add(1, Ordering::Relaxed);
                frame ^= 1;
                next += PERIOD;
                continue;
            }
            Ok(Input::Write(bytes)) => bytes,
            Ok(_) => continue,
        };
        let reply = match bytes.as_slice() {
            [key @ (b'C' | b'S' | b'T')] => {
                scene = *key;
                b"\x1b[H\x1b[2K$ ".as_slice()
            }
            b"x" if scene == b'C' => COMPLETE,
            b"x" => {
                let (first, last) = if scene == b'S' {
                    (b"\x1b[?2026h".as_slice(), TAIL)
                } else {
                    let first = TITLES[title];
                    title ^= 1;
                    (first, b"x".as_slice())
                };
                if !send(Output::from_bytes(first)) {
                    return;
                }
                thread::sleep(GAP);
                last
            }
            _ => continue,
        };
        if !send(Output::from_bytes(reply)) {
            return;
        }
    }
}

fn summarize(mut times: Vec<Duration>) -> (Value, usize) {
    let over = times
        .iter()
        .filter(|&&t| t > Duration::from_millis(5))
        .count();
    let index = (times.len() * 90).div_ceil(100) - 1;
    let p90 = times.select_nth_unstable(index).1.as_secs_f64() * 1000.;
    let max = times.iter().max().unwrap().as_secs_f64() * 1000.;
    let mut ms = distribution(times);
    ms["p90"] = json!(p90);
    ms["max"] = json!(max);
    (ms, over)
}

pub(super) fn session(post: &impl Fn(Option<u8>)) -> Option<Value> {
    thread::sleep(Duration::from_secs(2));
    let grid = samples().grid;
    if grid.0 <= PROMPT.len() + KEYS || grid.1 < 2 {
        return None;
    }
    let background = match background()? {
        Background::Spinner => "spinner",
        Background::Braille if grid.0 >= GRAPH_COLS && grid.1 > GRAPH_ROWS => "braille",
        Background::Braille => return None,
    };
    let mut runs = json!({});
    let mut baseline = None;
    for (command, name) in [(b'C', "complete"), (b'S', "split"), (b'T', "title")] {
        post(Some(command));
        thread::sleep(Duration::from_millis(500));
        let before = samples().counts;
        let sent = SENT.load(Ordering::Relaxed);
        let start = Instant::now();
        for i in 1..=KEYS {
            // Include time queued on the UI thread. A 50 ms cadence samples
            // different phases of the 33 ms refresh even with a slow echo.
            let key = Instant::now();
            samples().pending = Some(key);
            post(Some(b'x'));
            wait(|s| s.keys.len() >= i)?;
            if i < KEYS {
                thread::sleep(KEY_INTERVAL.saturating_sub(key.elapsed()));
            }
        }
        let seconds = start.elapsed().as_secs_f64();
        let frames = SENT.load(Ordering::Relaxed) - sent;
        let (times, after) = {
            let mut s = samples();
            if frames == 0 || s.keys.len() != KEYS || s.grid != grid {
                return None;
            }
            (std::mem::take(&mut s.keys), s.counts)
        };
        let (ms, over) = summarize(times);
        let max = ms["max"].as_f64()?;
        let delta = max - *baseline.get_or_insert(max);
        runs[name] = json!({
            "count": KEYS, "echo_ms": ms, "over_5_ms": over, "max_delta_ms": delta,
            "seconds": seconds, "frames": frames, "events": after.delta(before),
        });
    }
    Some(json!({
        "schema": 1, "os": env::consts::OS, "arch": env::consts::ARCH, "version": crate::version(),
        "grid": grid, "background": background, "period_ms": PERIOD.as_millis(), "gap_ms": GAP.as_millis(),
        "key_interval_ms": KEY_INTERVAL.as_millis(), "echo_frames": runs,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::PtyBytes;
    use hayatty_vt::Terminal;
    use std::sync::mpsc;

    #[test]
    fn only_the_character_packet_completes_each_echo() {
        let (tx, input) = mpsc::channel();
        tx.send(Input::Resize(80, 24)).unwrap();
        for key in *b"CxSxTxx" {
            tx.send(Input::Write(PtyBytes::copy(&[key]))).unwrap();
        }
        drop(tx);
        let (output, rx) = mpsc::channel();
        echo(input, |event| output.send(event).is_ok());
        let mut term = Terminal::new(80, 24, Default::default());
        let mut feed = |echoed: bool, held: bool, title: Option<&str>, row: &str| {
            let Output::Data(bytes) = rx.try_recv().unwrap() else {
                panic!("missing echo output");
            };
            let bytes = bytes.as_slice();
            assert_eq!(is_echo(bytes), echoed);
            assert_eq!(term.feed_display_segment(bytes), bytes.len());
            assert_eq!(term.modes().sync_output, held);
            assert_eq!(term.title(), title);
            assert_eq!(term.row_text(0).trim_end(), row);
        };
        feed(false, false, None, "$");
        feed(false, false, None, "$");
        feed(true, false, None, "$ x");
        feed(false, false, None, "$");
        feed(false, true, None, "$");
        feed(true, false, None, "$ x");
        feed(false, false, None, "$");
        feed(false, false, Some("work 0"), "$");
        feed(true, false, Some("work 0"), "$ x");
        feed(false, false, Some("work 1"), "$ x");
        feed(true, false, Some("work 1"), "$ xx");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn periodic_updates_leave_the_echo_row_and_cursor_untouched() {
        let mut term = Terminal::new(80, 24, Default::default());
        term.feed(b"$ xx");
        for (frame, expected) in FRAMES.into_iter().zip(["-", "|"]) {
            assert!(!is_echo(frame));
            assert_eq!(term.feed_display_segment(frame), frame.len());
            assert!(!term.modes().sync_output);
            assert_eq!(term.cursor(), (0, 4));
            assert_eq!(term.row_text(0).trim_end(), "$ xx");
            assert_eq!(term.row_text(1).trim_end(), expected);
        }
    }

    #[test]
    fn braille_peaks_move_without_touching_the_echo_row_or_scrolling() {
        let mut term = Terminal::new(GRAPH_COLS, GRAPH_ROWS + 1, Default::default());
        term.feed(b"$ xx");
        for phase in [0, 1, 0] {
            let frame = graph_frame(phase);
            assert!(!is_echo(&frame));
            assert_eq!(term.feed_display_segment(&frame), frame.len());
            assert!(!term.modes().sync_output);
            assert_eq!(term.cursor(), (0, 4));
            assert_eq!(term.row_text(0).trim_end(), "$ xx");
            let peaks: Vec<_> = term
                .row_text(2)
                .chars()
                .enumerate()
                .filter_map(|(x, ch)| (ch != '⠀').then_some(x))
                .collect();
            assert_eq!(peaks, [18 - phase * 5, 54 - phase * 5]);
            assert_eq!(term.row_text(GRAPH_ROWS).chars().count(), GRAPH_COLS);
        }
    }

    #[test]
    fn report_keeps_the_maximum_and_counts_only_delays_above_five_ms() {
        let times = (1..=60).rev().map(Duration::from_millis).collect();
        let (ms, over) = summarize(times);
        assert_eq!(ms, json!({"p50": 30.5, "p90": 54., "p99": 60., "max": 60.}));
        assert_eq!(over, 55);
    }
}
