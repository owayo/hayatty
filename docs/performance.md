# Hayatty performance comparisons

[日本語](performance.ja.md) · [Back to the README](../README.en.md)

## Performance compared with Ghostty on macOS

On December 28, 2026, we compared a release build of Hayatty 26.12.112 with Ghostty 1.4.0 on an Apple M2 (24 GiB, macOS 27.3.1, AC power). Both used one window and one tab, 120 columns × 40 rows, Menlo 13 pt and a 16 MiB scrollback limit. The tables show medians in bold with the minimum and maximum in parentheses.

### Log throughput

We timed six runs per synthetic log (about 150 MB) from the start of `cat` until the terminal reported the final cursor position. We did not measure time to the final frame or keystroke latency. The last column shows Hayatty’s throughput as a percentage of Ghostty’s.

| Log (MB/s) | Hayatty | Ghostty | Hayatty / Ghostty |
|---|---:|---:|---:|
| ASCII | **357.4**<br>(354.4–361.6) | **364.2**<br>(357.8–365.8) | 98% |
| Japanese | **355.0**<br>(328.2–357.7) | **360.3**<br>(311.7–362.9) | 99% |
| ANSI colors (SGR) | **326.2**<br>(316.8–329.4) | **237.0**<br>(231.9–237.7) | 138% |
| Progress bars (`█` and `░`) | **354.8**<br>(349.1–364.2) | **280.6**<br>(260.2–281.8) | 126% |

Hayatty processed logs with ANSI colors about 38% faster than Ghostty and progress bars about 26% faster. The ranges overlapped for ASCII and Japanese logs.

### CPU usage

With the cursor hidden, we measured four runs at idle (about five seconds) and while streaming all four logs three times (about 1.8 GB). CPU and memory figures cover the terminal process alone. CPU usage counts one fully occupied core as 100%.

| Metric | Hayatty | Ghostty |
|---|---:|---:|
| Idle CPU usage (%) | **0.04**<br>(0.04–0.05) | **0.54**<br>(0.44–0.65) |
| Idle interrupt wakeups/s | **1.2**<br>(1.2–1.2) | **15.8**<br>(15.5–22.3) |
| CPU usage while streaming (%) | **216.8**<br>(215.7–217.1) | **252.6**<br>(250.8–254.1) |
| CPU time while streaming (s) | **10.77**<br>(10.62–10.85) | **14.62**<br>(14.30–14.75) |
| Elapsed time while streaming (s) | **4.97**<br>(4.89–5.03) | **5.77**<br>(5.70–5.84) |

Hayatty used about 26% less CPU time while streaming. The stream took 4.97 seconds to finish in Hayatty and 5.77 seconds in Ghostty.

In the falling green letters test (`rain`), both terminals processed about 30 frames per second. Hayatty used 39.3% of one CPU core and Ghostty used 14.1%. These figures exclude GPU work.

### Memory usage

We measured each terminal’s physical footprint at the end of the idle interval and after each output stage. After output, we waited about 11–13 seconds for Hayatty to release spare window buffers and sampled Ghostty after about 2 seconds.

| Stage (MiB) | Hayatty | Ghostty |
|---|---:|---:|
| Idle | **34.3**<br>(34.2–34.4) | **74.0**<br>(73.7–74.2) |
| After 100,000 ASCII lines | **38.2**<br>(38.2–38.3) | **78.2**<br>(78.1–78.3) |
| After streaming | **68.6**<br>(54.0–81.9) | **81.9**<br>(81.1–83.2) |

Hayatty used about 54% less memory than Ghostty at idle. After streaming, Hayatty’s median was about 16% lower, but the ranges overlapped.

[Throughput method](development.md#compare-throughput-with-ghostty) · [Throughput samples (`1c312f0`)](benchmarks/throughput-2026-12-28.json) · [CPU and memory method](development.md#compare-memory-and-cpu-use-with-ghostty) · [CPU and memory samples (`1c312f0`)](benchmarks/resources-2026-12-28.json) · [Benchmark script](../scripts/compare-ghostty.py)

## Performance compared with Windows Terminal

On December 28, 2026, we compared Hayatty 26.12.112 with Windows Terminal 1.25.261221001 on Windows 11 x64 (build 26300, Ryzen 7 5700X). Hayatty used bundled ConPTY 1.25.261218001. We ran each terminal in the foreground at 120 columns × 40 rows for five rounds, alternating launch order. The tables show medians in bold with the minimum and maximum in parentheses.

### Log throughput

We used the same program in both terminals to write about 20 MB per synthetic log. Timing started with the first write and ended when the last synchronous write returned. The mixed stream ran all four logs once (about 80 MB).

The last column divides Hayatty’s throughput by Windows Terminal’s. The macOS test uses a different endpoint, so compare rates within each OS.

| Log (MB/s) | Hayatty | Windows Terminal | Hayatty / Windows Terminal |
|---|---:|---:|---:|
| ASCII | **204.80**<br>(201.62–206.51) | **205.60**<br>(200.24–207.64) | 1.00× |
| Japanese | **150.40**<br>(141.45–151.18) | **145.20**<br>(142.74–151.12) | 1.04× |
| ANSI colors (SGR) | **83.79**<br>(82.71–84.12) | **80.07**<br>(78.36–80.30) | 1.05× |
| Progress bars (`█` and `░`) | **107.65**<br>(105.38–108.76) | **105.92**<br>(105.02–107.85) | 1.02× |
| Mixed logs | **122.22**<br>(113.46–122.81) | **114.68**<br>(113.25–121.54) | 1.07× |

Hayatty processed logs with ANSI colors about 5% faster. Its median throughput for mixed logs was 1.07× that of Windows Terminal, but the ranges overlapped.

### CPU usage

We measured about five seconds at idle and one pass through the mixed stream. CPU and memory figures include each terminal and its dedicated `OpenConsole.exe` process. CPU usage counts one fully occupied core as 100%.

| Metric | Hayatty | Windows Terminal |
|---|---:|---:|
| Idle CPU usage (%) | **0.00**<br>(0.00–0.00) | **0.00**<br>(0.00–0.00) |
| CPU usage while streaming (%) | **157.33**<br>(153.02–163.11) | **214.55**<br>(191.37–217.25) |
| CPU time while streaming (s) | **1.06**<br>(1.00–1.11) | **1.42**<br>(1.34–1.52) |
| Elapsed time while streaming (s) | **0.65**<br>(0.65–0.71) | **0.70**<br>(0.66–0.71) |

Hayatty used about 25% less CPU time while streaming (1.06 seconds for Hayatty and 1.42 seconds for Windows Terminal).

### Memory usage

We measured working sets at idle and about 2 seconds after each output stage. Adding the working sets of two processes can count shared pages twice.

| Stage (MiB) | Hayatty | Windows Terminal |
|---|---:|---:|
| Idle | **36.07**<br>(36.05–39.62) | **114.40**<br>(114.17–114.65) |
| After 100,000 ASCII lines | **38.99**<br>(38.94–42.37) | **133.47**<br>(133.32–133.87) |
| After streaming | **54.01**<br>(52.98–56.30) | **171.92**<br>(168.02–176.27) |

Hayatty’s working set was 78.32 MiB smaller than Windows Terminal’s at idle and 117.91 MiB smaller after streaming. We calculated the differences before rounding the medians.

[Method](development.md#compare-with-windows-terminal) · [Samples (`1c312f0`)](benchmarks/windows-terminal-2026-12-28.json)

## Input latency during Braille graph updates

Run `HAYATTY_MEASURE_ECHO_FRAMES=braille make measure-ui` to measure how long typed characters take to appear while a Braille graph shifts every 33 ms. [Run the benchmark and read the results](development.md#compare-startup-input-redraws-and-idle-load)
