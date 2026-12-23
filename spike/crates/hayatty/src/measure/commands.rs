//! Time a synthetic Enter through the first completed paint of the next OSC 133 prompt.
use super::{Counts, Samples, distribution, samples, wait};
use crate::{
    app::App,
    shell::{Input, Output},
};
use serde_json::{Value, json};
use std::{
    env,
    sync::{OnceLock, mpsc::Receiver},
    thread,
    time::{Duration, Instant},
};

const PAUSE: Duration = Duration::from_millis(1200);
const COMMANDS: usize = 7;
const WARMUP: u64 = 64;
const PROMPT: &str = "\x1b]133;A\x07PS> \x1b]133;B\x07";

pub(super) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| env::var("HAYATTY_MEASURE_COMMANDS").as_deref() == Ok("1"))
}

pub(super) fn echo(input: Receiver<Input>, send: impl Fn(Output) -> bool) {
    // Start at the bottom of an already populated screen so every sample scrolls.
    let replies = [0, 1]
        .map(|status| format!("check\r\n\x1b]133;C\x07result\r\n\x1b]133;D;{status}\x07{PROMPT}"));
    let mut screen = PROMPT.to_owned();
    for i in 0..WARMUP {
        screen.push_str(&replies[(i % 2) as usize]);
    }
    if !send(Output::from_bytes(screen.as_bytes())) {
        return;
    }
    let mut next = 0;
    for event in input {
        if let Input::Write(bytes) = event
            && bytes.as_slice() == b"\r"
        {
            if !send(Output::from_bytes(replies[next].as_bytes())) {
                return;
            }
            next ^= 1;
        }
    }
}

#[derive(Default)]
pub(super) struct Timing {
    prompt: u64,
    status: Option<i32>,
    size: (i32, i32),
    full_paints: u64,
    finished: Option<(Instant, Counts, u64)>,
}

// A WM_PAINT with no update region must not acknowledge a new prompt.
pub(crate) fn presented(app: &App, full: bool) {
    if !enabled() || !super::active() || super::pipeline::active() {
        return;
    }
    let mut s = samples();
    let timing = &mut s.commands;
    timing.full_paints += u64::from(full);
    let term = &app.tab().term;
    let prompt = term.shell_directory().1;
    if !app.holding_frame() && prompt != timing.prompt {
        timing.prompt = prompt;
        timing.status = term.commands().back().and_then(|block| block.status);
        timing.size = (app.width, app.height);
        timing.finished = None;
    }
}

// The common hook runs after EndPaint. Freeze both time and counters here,
// before the driver wakes or another window update arrives.
pub(super) fn painted(s: &mut Samples, end: Instant) {
    let timing = &mut s.commands;
    if timing.prompt != 0 {
        timing
            .finished
            .get_or_insert((end, s.counts, timing.full_paints));
    }
}

pub(super) fn session(post: &impl Fn(Option<u8>)) -> Option<Value> {
    let ready = |s: &Samples| s.commands.finished.is_some();
    wait(ready)?;
    let (grid, size) = {
        let s = samples();
        (s.grid, s.commands.size)
    };
    let mut times = Vec::with_capacity(COMMANDS);
    let mut runs = Vec::with_capacity(COMMANDS);
    let mut full_paints = 0;
    for i in 0..COMMANDS {
        thread::sleep(PAUSE);
        let prompt = WARMUP + 1 + i as u64;
        let (before, full_before) = {
            let s = samples();
            if s.commands.prompt != prompt {
                return None;
            }
            (s.counts, s.commands.full_paints)
        };
        let start = Instant::now();
        post(Some(b'\r'));
        wait(|s| s.commands.prompt > prompt && ready(s))?;
        let s = samples();
        let status = s.commands.status?;
        if s.commands.prompt != prompt + 1
            || status != (i % 2) as i32
            || s.grid != grid
            || s.commands.size != size
        {
            return None;
        }
        let (end, after, full) = s.commands.finished?;
        let elapsed = end.checked_duration_since(start)?;
        times.push(elapsed);
        full_paints += full - full_before;
        runs.push(json!({
            "status": status, "enter_to_paint_ms": elapsed.as_secs_f64() * 1000.,
            "full_paints": full - full_before, "events": after.delta(before)
        }));
    }
    Some(json!({
        "schema": 1, "grid": grid, "window": size,
        "commands": {
            "count": COMMANDS, "pause_ms": PAUSE.as_millis(),
            "enter_to_paint_ms": distribution(times), "full_paints": full_paints,
            "samples": runs
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::PtyBytes;
    use hayatty_vt::Terminal;
    use std::sync::mpsc;

    #[test]
    fn only_enter_finishes_a_command_and_starts_the_next_prompt() {
        let (tx, input) = mpsc::channel();
        tx.send(Input::Resize(80, 24)).unwrap();
        for key in *b"x\r\r" {
            tx.send(Input::Write(PtyBytes::copy(&[key]))).unwrap();
        }
        drop(tx);
        let (output, rx) = mpsc::channel();
        echo(input, |event| output.send(event).is_ok());
        let mut term = Terminal::new(80, 24, Default::default());
        for (index, expected) in [1, 0, 1].into_iter().enumerate() {
            let Output::Data(bytes) = rx.try_recv().unwrap() else {
                panic!("missing command output");
            };
            term.feed(bytes.as_slice());
            let block = term.commands().back().unwrap();
            assert_eq!(block.status, Some(expected));
            assert_eq!(
                term.extract_text(block.input, block.output).trim_end(),
                "check"
            );
            assert_eq!(term.shell_directory().1, WARMUP + 1 + index as u64);
            assert_eq!(term.row_text(23).trim_end(), "PS>");
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn repeated_paints_do_not_move_the_end_of_a_sample() {
        let mut s = Samples::default();
        let start = Instant::now();
        painted(&mut s, start);
        assert!(s.commands.finished.is_none());
        s.commands.prompt = 1;
        s.counts.paints = 1;
        painted(&mut s, start);
        s.commands.full_paints = 1;
        s.counts.paints += 1;
        painted(&mut s, start + PAUSE);
        let (end, counts, full) = s.commands.finished.unwrap();
        assert_eq!((end, counts.paints, full), (start, 1, 0));
    }
}
