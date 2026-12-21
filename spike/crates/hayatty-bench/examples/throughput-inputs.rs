//! `make compare-ghostty` 用。両端末に同じログと、暖機用の先頭 10 万行を渡す。

use std::path::Path;
use std::{env, fs, io};

use hayatty_bench::inputs::{Kind, generate};

const BYTES: usize = 150_000_000;

fn gauges() -> Vec<u8> {
    let mut cycle = String::new();
    for n in 0..=12 {
        let color = match n {
            0..=8 => 35,
            9..=10 => 208,
            _ => 196,
        };
        cycle.push_str(&format!(
            "  week   \x1b[38;5;{color}m{}\x1b[38;5;242m{}\x1b[0m   {:3}%  reset  4h 25m\r\n",
            "█".repeat(n),
            "░".repeat(12 - n),
            n * 100 / 12,
        ));
    }
    cycle.as_bytes().repeat(BYTES.div_ceil(cycle.len()))
}

fn write_input(dir: &Path, name: &str, data: &[u8]) -> io::Result<()> {
    let end = data
        .iter()
        .enumerate()
        .filter(|&(_, &b)| b == b'\n')
        .nth(99_999)
        .expect("expected at least 100,000 lines")
        .0;
    fs::write(dir.join(format!("{name}.warm")), &data[..=end])?;
    fs::write(dir.join(format!("{name}.log")), data)
}

fn main() -> io::Result<()> {
    let output = env::args_os().nth(1).expect("pass a new output directory");
    let dir = Path::new(&output);
    fs::create_dir(dir)?;
    for kind in [Kind::Ascii, Kind::Japanese, Kind::Sgr] {
        write_input(dir, kind.name(), &generate(kind, BYTES))?;
    }
    write_input(dir, "gauge", &gauges())
}
