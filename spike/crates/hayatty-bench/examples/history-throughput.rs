//! Compare the desktop queue with inline compression using the same synthetic input.
#[path = "../../hayatty/src/compression.rs"]
#[allow(dead_code)] // Nothing goes idle here.
mod compression;

use hayatty_bench::{
    inputs::{Kind, generate},
    measure::{LoadProbe, wait_until_quiet},
};
use hayatty_vt::Terminal;
use std::{
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

fn finish(t: &mut Terminal) {
    let start = Instant::now();
    while t.history().pending_bytes() != 0 {
        t.history_mut().install_ready();
        if t.history().pending_bytes() != 0 {
            assert!(start.elapsed() < Duration::from_secs(10), "missing result");
            thread::park_timeout(Duration::from_millis(10));
        }
    }
}

fn run(data: &[u8], round: usize, mode: &str) -> (u64, u64, bool) {
    let mut t = Terminal::new(120, 40, Default::default());
    let owner = thread::current();
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || owner.unpark());
    if mode != "inline" {
        compression::enable(&mut t, &wake);
    }
    let load = LoadProbe::start();
    let start = Instant::now();
    for chunk in data.chunks(65536) {
        t.history_mut().install_ready();
        t.feed(chunk);
        if mode == "paced" {
            finish(&mut t);
        }
    }
    let elapsed = start.elapsed().as_secs_f64();
    finish(&mut t);
    let total = start.elapsed().as_secs_f64();
    let background = load.finish();
    let other = background.map_or_else(|| "n/a".to_string(), |n| format!("{:.2}", n * 100.));
    let h = t.history();
    let mb = data.len() as f64 / 1e6;
    println!(
        "{round},{mode},{:.2},{:.2},{},{},{},{other}",
        mb / elapsed,
        mb / total,
        h.line_count(),
        h.stats().compressed_inline,
        h.stats().compressed_blocks
    );
    (
        h.line_count(),
        h.debug_checksum(),
        background.is_none_or(|n| n <= 0.08),
    )
}

fn main() {
    let data = generate(Kind::Ascii, 150_000_000);
    println!("round,mode,feed_MB_s,complete_MB_s,lines,inline,packed,other_cpu_pct");
    let mut fast = None;
    for r in 1..=5 {
        let modes = if r % 2 == 1 {
            ["inline", "desktop"]
        } else {
            ["desktop", "inline"]
        };
        for mode in modes {
            for attempt in 1..=5 {
                wait_until_quiet(5, 0.08);
                let (lines, checksum, quiet) = run(&data, r, mode);
                if mode == "desktop" {
                    fast = Some((lines, checksum));
                }
                if quiet {
                    break;
                }
                if attempt == 5 {
                    eprintln!("busy desktop: no quiet sample for {mode} in round {r}");
                }
            }
        }
    }
    let (lines, checksum, _) = run(&data, 6, "paced");
    let (fast_lines, fast_checksum) = fast.unwrap();
    assert!(lines.abs_diff(fast_lines) * 100 <= lines * 5);
    if lines == fast_lines {
        assert_eq!(checksum, fast_checksum);
    }
}
