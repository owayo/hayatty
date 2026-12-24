//! `make compare-ghostty` 用。両端末に同じログと、暖機用の先頭 10 万行を渡す。
//! `make compare-ghostty-resources` で流す、落ちる文字の画面（`rain.ansi`）も作る。

use std::path::Path;
use std::{env, fs, io};

use hayatty_bench::inputs::{Kind, generate};
use hayatty_bench::rain;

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

fn write_input(dir: &Path, name: &str, data: &[u8], bytes: usize) -> io::Result<()> {
    let end = data
        .iter()
        .enumerate()
        .filter(|&(_, &b)| b == b'\n')
        .nth(99_999)
        .expect("expected at least 100,000 lines")
        .0;
    fs::write(dir.join(format!("{name}.warm")), &data[..=end])?;
    let len = if bytes == BYTES {
        data.len()
    } else {
        line_end(data, bytes)
    };
    fs::write(dir.join(format!("{name}.log")), &data[..len])
}

fn line_end(data: &[u8], bytes: usize) -> usize {
    data[bytes - 1..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(data.len(), |i| bytes + i)
}

#[test]
fn reduced_input_ends_after_the_complete_line() {
    let log = "ab\r\n日本語\r\n".as_bytes();
    assert_eq!(line_end(log, 3), 4);
    assert_eq!(line_end(log, 4), 4);
    assert_eq!(line_end(log, 5), log.len());
}

fn main() -> io::Result<()> {
    let output = env::args_os().nth(1).expect("pass a new output directory");
    let dir = Path::new(&output);
    let bytes = match env::args_os().nth(2) {
        None => BYTES,
        Some(n) => {
            n.to_str()
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|n| (1..=150).contains(n))
                .ok_or(io::ErrorKind::InvalidInput)?
                * 1_000_000
        }
    };
    fs::create_dir(dir)?;
    for kind in [Kind::Ascii, Kind::Japanese, Kind::Sgr] {
        write_input(dir, kind.name(), &generate(kind, BYTES), bytes)?;
    }
    write_input(dir, "gauge", &gauges(), bytes)?;
    // 比較の道具は、コマごとにカーソルの位置を尋ねて待つ。どのコマも、最後の行の先頭で終える。
    let frames = rain::clip(120, 40, 90);
    fs::write(dir.join("rain.ansi"), frames.join("\x1b[40H") + "\x1b[40H")
}
