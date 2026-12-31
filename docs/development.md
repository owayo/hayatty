# Developing Hayatty

[README](../README.en.md) · [日本語](development.ja.md)

## Requirements

| Target | Build tools |
|---|---|
| Windows x64 | MSVC C++ build tools and the Windows SDK |
| macOS on Apple silicon | Xcode Command Line Tools |

Install [mise](https://mise.jdx.dev/) to use the versions in [mise.toml](../mise.toml). The ConPTY tools and live recording require Windows.

CI and release builds use the tools recorded in [mise.lock](../mise.lock). When changing a tool version, run `mise lock -p windows-x64 -p macos-arm64 -p linux-x64` at the repository root and commit the updated lockfile.

## Installation

Review [mise.toml](../mise.toml) and run `mise trust` from the repository root on first use. Choose the command for your OS.

| OS | Command | Local installation |
|---|---|---|
| Windows x64 (PowerShell) | `.\install.bat` | `%LOCALAPPDATA%\Programs\Hayatty\hayatty.exe` |
| macOS (Apple silicon) | `./install.sh` | `/Applications/Hayatty.app` |

Both scripts run `mise install` and `mise exec -- make install`. They build the app and run its installed `--check` command. Run the same command again to update. The scripts leave your PATH unchanged.

On Windows, `install.bat`, `make install` and `make dev` forcibly stop all instances of the destination `hayatty.exe` immediately before an update, including background MCP bridges. **Save your work first. Active shells will close.** Use another terminal so the installer can keep running when Hayatty exits. Other installations stay open. Running `make verify-install` leaves all processes running.

On Mac, updates and removals stop if the selected installation is in use. Save your work, quit that copy of Hayatty and any clients using its MCP server, then retry from another terminal.

The default install opens the new app after verification. After migration, it also removes a verified copy from the old default location (`~/Applications`) once it confirms that copy is no longer in use.

To keep using the same signing certificate across local updates on Mac, choose a certificate from `security find-identity -v -p codesigning` and run `git config --local hayatty.codesignIdentity "<certificate hash>"` once. macOS may ask you to grant permissions again when you change signatures.

This setting applies only when you install from this checkout into `/Applications`. If signing with the chosen certificate fails, the update stops. Run `git config --local --unset hayatty.codesignIdentity` to restore the default ad hoc signing.

Windows uses the same setup program as a release. Open Hayatty from the Start menu. The desktop shortcut is selected by default and the installer remembers your choice when updating. To omit it from a local build, run `mise exec -- make install DESKTOP_SHORTCUT=0`. Use `1` to re-enable it.

To use a different directory, set `INSTALL_DIR` for each command. For example, after setting up mise, you can test a separate installation in the repository's ignored build directory.

```bash
mise exec -- make install INSTALL_DIR="spike/target/local bin"
mise exec -- make verify-install INSTALL_DIR="spike/target/local bin"
mise exec -- make uninstall INSTALL_DIR="spike/target/local bin"
```

On Windows a custom `INSTALL_DIR` uses a standalone copy without shortcuts or an entry in Installed apps. That mode and the local Mac installer keep a SHA-256 receipt beside the app. They refuse to overwrite or remove unrecognized files and restore the previous copy if the new build fails its checks.

Windows source installs, installation tests and packaging scripts fetch `Microsoft.Windows.Console.ConPTY` from NuGet on first use. [packaging/Directory.Packages.props](../packaging/Directory.Packages.props) pins the version and SHA-256 values. For an offline build, place the matching `microsoft.windows.console.conpty.<version>.nupkg` in `spike/target/conpty-pkg/`. The packaging script checks the archive and both x64 binaries against those hashes and verifies both Microsoft signatures. The setup executable and ZIP include the binaries and their MIT license.

Regular dependency updates include ConPTY. To preview just NuGet updates, run `mise exec -- depup --nuget --dry-run --diff` at the repository root. Apply with `mise exec -- depup --nuget`. For eligible stable releases, depup updates the `PackageVersion` version and the three checksums under its custom `DepupSha256` element together. The dot denotes the entire archive. The other two lines identify members. Review paths and licensing, then run `make test-install` to check that the app accepts the updated files. The way OpenConsole is started is undocumented, so compare `src/winconpty/winconpty.cpp` from the matching [microsoft/terminal](https://github.com/microsoft/terminal) release with [launch.rs](../spike/crates/hayatty-pty/src/launch.rs). Finish with a 60-minute run of the [soak test](#keep-many-terminals-busy-on-windows) on the new version. On first use mise builds the NuGet-capable depup from source.

The installer selects **Add "Open with Hayatty" to Explorer** by default. To change it, choose **Settings → Windows → Add “Open with Hayatty” to folder menu**. Updates retain your choice. For local builds, run `mise exec -- make install EXPLORER_MENU=0` to disable the menu or use `1` to enable it.

## Development

Run `make setup` once, then `make ci` to check formatting, run Clippy and execute the tests. If mise is inactive in your shell, prefix each command with `mise exec --`.

CI skips pushes and pull requests to `main` that change only the root README files or `docs/`. Changes to the [decision log](adr/12-decisions.md) still run CI because an integration test compares its index with its headings.

A new push to a pull request cancels its older runs. On `main`, every push keeps its Ubuntu and Windows results. For macOS, only the job in progress and the newest waiting job are kept.

Ubuntu runs `make ci-linux` to check formatting across the workspace and run Clippy and tests on the portable crates. For the app, `make check-targets` only runs Clippy on the code for Windows and macOS. This finds mistakes in the code for one OS without waiting for a macOS runner. It does not check the C and C++ code, linking or behavior at run time. Windows x64 and Apple silicon runners build the app, run platform-specific tests and verify installation. On macOS, [one runner](adr/0148-macos-ci.md) handles everything from the initial checks through uninstallation.

The first build fetches the [emoji dictionaries](../spike/crates/hayatty/build/emoji.rs), verifies their SHA-256 checksums and caches them in `$CARGO_HOME/hayatty/emoji`. Set `HAYATTY_EMOJI_CACHE` to use a different directory. Searches work offline.

| Command | Purpose |
|---|---|
| `make setup` | Install the toolchain (mise) and dependencies |
| `make build` | Build a debug binary |
| `make release` | Build a release binary |
| `make icons` | Export the README, Windows and macOS icons |
| `make run` | Run the debug binary (arguments via ARGS="...") |
| `make measure-ui` | Measure startup, input, drawing and idle load in release mode and save JSON |
| `make compare-builds ARGS="<before> <after>"` | Alternate the `make measure-ui` trial between two commits or executables |
| `make test-compare-builds` | Check the order, retries and statistics of that comparison without opening a window |
| `make compare-ghostty` | Compare Hayatty and Ghostty log throughput on macOS |
| `make compare-ghostty-resources` | Compare Hayatty and Ghostty memory and CPU usage on macOS |
| `make installer` | Build the desktop installer and portable archive in dist |
| `make install` | Install the release app to INSTALL_DIR and run its checks |
| `make dev` | Install the debug app to INSTALL_DIR and run its checks |
| `make verify-install` | Check the installed app without rebuilding |
| `make test-install` | Test installation, update and removal in a temporary directory |
| `make uninstall` | Remove the managed app from INSTALL_DIR |
| `make test` | Run the tests |
| `make lint` | Run clippy with warnings as errors |
| `make fmt` | Format the code (rewrites files) |
| `make fmt-check` | Check the formatting (no changes) |
| `make check` | Run fmt-check and lint (no changes) |
| `make ci` | Check and test the full workspace on Windows or macOS |
| `make check-targets` | Run Clippy on the app for Windows and macOS (add both targets with `rustup target add` first) |
| `make ci-linux` | Check all formatting, run Clippy and tests on portable crates and run Clippy on the app for both systems |
| `make help` | Show this help |

`make release` builds the app and tools locally. `make installer` creates a per-user NSIS setup executable and ZIP on Windows. On Mac it creates an arm64 DMG (recommended), a PKG and a tar.gz of Hayatty.app.

The Windows executables include the C runtime, so they start on PCs without the Visual C++ Redistributable. The setting is in [.cargo/config.toml](../.cargo/config.toml) and applies when Cargo runs inside the repository. Cargo ignores it while the `RUSTFLAGS` environment variable is set, so unset that variable before building.

On Windows, `make install`, `make dev`, `make verify-install`, `make installer` and `make store` read which DLLs each executable and DLL needs. They stop at any name missing from the [list of Windows DLLs that Hayatty uses](../packaging/imports.ps1). To see the names, run this in PowerShell from the repository root. The runtime is included if `VCRUNTIME140.dll` does not appear.

```powershell
. .\packaging\imports.ps1
Get-HayattyImport "$env:LOCALAPPDATA\Programs\Hayatty\hayatty.exe"
```

When you start using another DLL from Windows, add it to that list. If the MCP relay (`hayatty --mcp`) does not use it, also add it to `delay_load` in [build.rs](../spike/crates/hayatty/build.rs), which loads it on first use. Only DLLs that every Windows installation includes belong there.

The [Release](../.github/workflows/release.yml) workflow leaves `dry_run` unchecked by default. With this setting, a run on `main` pushes the version commit and annotated tag together, then builds the Windows and Mac packages from that tag. The workflow publishes the files and SHA256SUMS after verification. The commit and tag remain even if a build or verification fails.

After publication, [Update Homebrew](../.github/workflows/homebrew.yml) updates the [Homebrew cask](https://github.com/owayo/homebrew-hayatty/blob/main/Casks/hayatty.rb) in parallel with Microsoft Store submission. It updates the version and hash together after checking the published DMG against SHA256SUMS for that release. Dry runs leave the tap unchanged.

If verification fails just after publication, **rerun only the failed jobs** in the same run. For an existing stable release with that tag, the job skips creation and compares the names and SHA-256 digests of the five packages and SHA256SUMS with the build artifacts. Missing or mismatched files stop the job. Published files stay unchanged.

To repair the tap independently, run `gh workflow run homebrew.yml --ref main`. If the cask already matches the latest stable release, the job checks write access with `git push --dry-run` without making a commit. It stops if the checksum changes for the same version or the cask is newer. Run `make test-homebrew` to test publication retries and the cask update logic.

The `Homebrew` environment limits the deploy key for `owayo/homebrew-hayatty` to the `main` branch. The job stops before checkout if the key is missing. If only manual runs succeed, check that the `homebrew` job in [Release](../.github/workflows/release.yml) passes the key to the [distribution workflow](../.github/workflows/homebrew.yml).

**To test without publishing, check `dry_run` before starting the workflow.** The workflow verifies both installers without creating a commit, tag or release. You can download the artifacts from the workflow run.

The Windows installer and Mac package have no publisher signature. The Mac app is ad hoc signed and has no notarization.

## Verification

### Compare throughput with Ghostty

Use a Mac with Apple silicon, Ghostty at `/Applications/Ghostty.app` and about 650 MB of temporary space. After the initial `make setup`, wait for the desktop to become idle and run this command from the repository root.

```bash
make compare-ghostty
```

The [benchmark script](../scripts/compare-ghostty.py) creates a release build of Hayatty in a temporary folder. It leaves your installed apps and settings in place. Keep the test windows in front as they open in order, Hayatty → Ghostty → Ghostty → Hayatty.

- The [input generator](../spike/crates/hayatty-bench/examples/throughput-inputs.rs) creates four synthetic logs. Each app instance warms up with the first 100,000 lines of each log and runs three passes, rotating the input order.
- Timing starts just before launching `/bin/cat` and ends when the terminal replies to a cursor position query (`CSI 6 n`) with row 40, column 1 after the output. One MB is 1,000,000 bytes.
- Each run is paired with the corresponding run in the other app. If either app was in the background at the start or end, both runs are excluded. The ratio divides the Hayatty median by the Ghostty median.

The default output path for all runs is `spike/target/throughput-*.json`. To recalculate the README table from the saved measurements, run the following command.

```bash
/usr/bin/python3 -I scripts/compare-ghostty.py --report docs/benchmarks/throughput-2026-12-28.json
```

### Compare memory and CPU use with Ghostty

Use the same setup as the throughput test and run `make compare-ghostty-resources` separately. Each app starts four times in a fresh process. The launch order alternates between pairs. Each run uses one window and one tab with the cursor hidden.

1. Clear the screen and wait one second. Measure CPU usage and interrupt wakeups per second over about five idle seconds. Record memory at the end of that interval.
2. Output the first 100,000 lines of the ASCII log, wait for the window buffers to settle and record memory.
3. Stream all four logs three times in a single `cat` invocation, rotating their order for a total of about 1.8 GB. Measure CPU usage and CPU time from just before launch until just after the cursor position reply. Record memory again after the same wait.
4. Show a rainbow video at 30 frames per second for three seconds and measure CPU usage. Every frame rewrites the whole screen with upper half blocks (`▀`), each in its own pair of 24-bit colors.
5. Scroll a six-color diff on a colored background at 60 lines per second for three seconds and measure CPU usage.
6. Show green letters that fall from the top of the screen at 30 frames per second for three seconds and measure CPU usage. The letters are halfwidth katakana, digits and symbols. Each frame writes only the cells that changed.

The [sampling helper](../scripts/terminal-usage.c) reads the terminal process counters with macOS `proc_pid_rusage`. Each memory sample is the physical footprint (`ri_phys_footprint`) at that point. CPU time adds user and system time. CPU usage divides that sum by elapsed time. These measurements exclude `cat`, the benchmark processes and WindowServer. Ghostty draws on the GPU, and that load is not included either.

Steps 4 to 6 wait for the terminal to process each frame or line before sending the next. If `Rainbow video frames/s` or `Falling letters frames/s` falls well below 30, or `Scrolling diff lines/s` well below 60, the terminal cannot keep up, and CPU usage alone is not a fair comparison. All of these rates count processed output. A terminal that draws on another thread may skip frames, so 30 does not mean that every frame was shown.

Memory after each output stage is read once the spare window buffers are gone. Core Animation keeps two extra buffers after Hayatty's last frame and releases them 1 to 45 seconds later. Two seconds after the output ends, the script counts the buffers with `vmmap` and waits until at most one is left. After 60 seconds it reads memory anyway.

Ghostty holds three buffers of its own for as long as its window is visible, so its memory is read after two seconds. The JSON file records the wait as `settled_seconds` and the last count for Hayatty as `settled_buffers`. The count is 0 if `vmmap` fails or if macOS names the buffers differently, and memory is then read right away. Any count other than 1 adds a label to the table row, for example `Hayatty buffers unsettled in 1/4`.

If either app is in the background at the start or end of any interval or during a memory sample, the whole pair is excluded from all metrics. All runs are saved to `spike/target/resources-*.json` by default. To recalculate the README table, run the following command.

```bash
/usr/bin/python3 -I scripts/compare-ghostty.py --report docs/benchmarks/resources-2026-12-28.json
```

### Check the installed core

Run `& "$env:LOCALAPPDATA\Programs\Hayatty\hayatty.exe" --check | Out-Host` in PowerShell or `/Applications/Hayatty.app/Contents/MacOS/hayatty --check` on Mac. From the repository, you can use the same make target on either OS.

```bash
mise exec -- make verify-install
```

The check feeds synthetic data into the core. It checks that `A日本語B` occupies eight cells, copies a wrapped line without extra whitespace, and retrieves a line from compressed history after resizing. Expect three `OK` lines and exit code 0. A failed check returns 1. No recording or benchmark starts.

To remove the default installation, run `mise exec -- make uninstall`.

### Check what gets copied

```bash
mise exec -- cargo test --locked --manifest-path spike/Cargo.toml -p hayatty-vt --test softwrap_copy
```

The [copy tests](../spike/crates/hayatty-vt/tests/softwrap_copy.rs) check that terminal wrapping adds no newlines to a copied command. They cover the screen, scrollback and resizing.

One test starts an 80-column line with `x` followed by Japanese text. The last column is too narrow for the next two-cell character. Copying the line must recover the original text without an extra space or newline.

### Compare editing operations

```bash
mise exec -- cargo test --locked --manifest-path spike/Cargo.toml -p hayatty-bench --test editing_differential
```

The [comparison tests](../spike/crates/hayatty-bench/tests/editing_differential.rs) feed the same input to Hayatty and Alacritty. An unexpected difference fails the test. Both test suites use synthetic input.

### Compare with Windows Terminal

For the README comparison, we closed other Windows Terminal windows and ran Hayatty with bundled ConPTY and Windows Terminal one at a time in the foreground. Both used 120 columns × 40 rows. We launched Windows Terminal with `wt.exe -w new --size 120,40` and alternated which terminal ran first.

We adapted the [writer](../scripts/console-usage.cs) startup code to support Windows Terminal. It wrote identical logs synchronously in 64 KiB chunks. Timing ended when the last write returned. CPU and memory figures include each terminal and its dedicated `OpenConsole.exe` process.

[Samples](benchmarks/windows-terminal-2026-12-28.json) · [Test conditions and interaction results](https://github.com/owayo/hayatty/issues/575#issuecomment-8142379534)

### Compare Windows Command Prompt

Run `make compare-cmd` on an idle Windows 11 x64 desktop. Keep each window in front while it runs. A full run can take tens of minutes. Use these commands to reproduce the three legacy configurations and replay a saved report.

```powershell
make compare-cmd ARGS="-Both -Rounds 5 -Megabytes 20 -MixedRepeats 1"
powershell.exe -NoProfile -File scripts/compare-cmd.ps1 -Report docs/benchmarks/cmd-conpty-2026-12-24.json
```

The [driver](../scripts/compare-cmd.ps1) runs cmd.exe and the same [writer](../scripts/console-usage.cs) in release Hayatty and in a standalone conhost.exe at 120 × 40 with UTF-8 and VT processing. Hayatty uses temporary settings with a 16 MiB scrollback limit. Without a switch it compares inbox ConPTY with Command Prompt. Use `-Bundled` for bundled ConPTY or `-Both` to include both versions in each round. The driver verifies the bundled binaries using the distribution checks, stages them in a temporary directory and checks that Hayatty starts OpenConsole.exe.

Each of five rounds includes five idle seconds, 100k ASCII lines, four ~150 MB logs (ASCII, Japanese, ANSI color and gauges), then three passes of the four logs together. Set `-Megabytes` (1–150) and `-MixedRepeats` (1–3) to adjust the load. The first terminal and the first input rotate each round. Timing ends when the synchronous 64 KiB writes return. ConPTY can handle cursor queries itself, so this endpoint differs from the Mac comparison.

CPU (100% per core) and memory cover Hayatty plus its host versus the classic console host. All configurations exclude cmd.exe and the writer. Private bytes measure private committed memory. Working sets include shared resident pages and may double count them. Memory is sampled two seconds after each interval. Each median uses only rounds where every configuration was in front at the beginning, end and memory snapshot of that stage. The JSON retains excluded trials too.

Each run saves its results to `spike/target/cmd-<timestamp>-<pid>.json`. You can also use `-Report` with the two-way measurements [before](benchmarks/cmd-2026-12-21.json) and [after](benchmarks/cmd-history-2026-12-21.json) the history compression change.

### Measure time to the first prompt on Windows

Alternate runs with host tracking (`track`) and normal startup (`normal`). Start a fresh process each time with 1 or 20 sessions. Test the inbox version first, then set `HAYATTY_CONPTY_DIR` to the bundled directory and repeat. The output gives the time from each session’s creation request to receiving the first cmd prompt (µs), plus the benchmark process’s CPU time during two idle seconds (ms) and private bytes after all prompts arrive. It excludes rendering and child process resource usage.

```powershell
mise exec -- cargo build --locked --release --manifest-path spike/Cargo.toml -p hayatty-bench --example conpty_prompt
foreach ($n in 1, 20) {
    1..5 | ForEach-Object {
        ./spike/target/release/examples/conpty_prompt.exe track $n
        ./spike/target/release/examples/conpty_prompt.exe normal $n
    }
}
```

### Keep many terminals busy on Windows

Run this after updating ConPTY or changing the PTY code. Twenty terminals share the I/O thread that tabs use. They keep writing numbered lines while the tool checks for missing, repeated or reordered lines, replies to input and exit codes. Half of the terminals stay open to the end. The rest close and reopen. The tool also resizes them and runs other processes inside. Like the app, it collects output for a short time before taking it. Output that arrives over a second late counts as a fault.

```powershell
. ./packaging/conpty.ps1
New-HayattyConPty "$env:TEMP/hayatty-conpty" # delete the folder first if it exists
$env:HAYATTY_CONPTY_DIR = "$env:TEMP/hayatty-conpty" # omit to use inbox ConPTY
mise exec -- cargo build --locked --release --manifest-path spike/Cargo.toml -p hayatty-bench --example conpty_soak
./spike/target/release/examples/conpty_soak.exe quick
./spike/target/release/examples/conpty_soak.exe 60 > spike/target/conpty-soak.json
```

`quick` finishes within a minute. It first checks that the tool catches faults it injects, then exercises everything for 30 seconds. For a longer run, pass the number of minutes. You can add the number of terminals (20 by default) and the output per terminal in KB/s (64 by default). After updating ConPTY, run it for 60 minutes. It opens more than 2,500 terminals, enough to catch a startup fault that shows up once in about 500.

Any fault makes the tool exit with code 1 and appears on standard error and under `failures` in the JSON. `opened` counts the terminals opened. `deaf` counts those that never processed any input, and `ungreeted` counts bundled terminals whose startup query never arrived. `samples` records memory, handles and threads every minute. Steady growth counts as a fault. OpenConsole keeps some freed memory, so its usage climbs for the first few gigabytes of output even without a leak. Only growth beyond twice the initial size counts there.

The input round trips in `round_trips` include the time spent collecting output, up to about 16 ms. Load from other processes lengthens them, too. Compare `samples` whose `machine_cpu_percent` is low. Stopping the tool early leaves no child processes behind.

### Measure PTY and rendering stages

Run `make measure-pty` on either desktop. Each of the four synthetic logs defaults to ~150 MB and five rounds. Adjust `HAYATTY_PTY_MB` (1–150) and `HAYATTY_PTY_ROUNDS` (1–100). Leave the windows untouched. Reports go to `spike/target/hayatty-pty-<time>-<pid>.json`. Windows runs hayatty-emit under cmd.exe with inbox ConPTY. macOS runs /bin/cat. Compare one read per event (`single`), up to 64 individual reads (`drain`), grouped delivery (`batch`), up to 32 consecutive empty reads during a burst (`retry`) and the same with user-initiated QoS (`native`). All modes use the same queue limits.

Every stage runs at 120 columns × 40 rows. The command checks the terminal size after each trial. If it differs, the command prints the actual size and stops without saving a report. On Windows this can happen when the window does not fit on the screen or the display scale is not a multiple of 25%.

The window size comes from [measurement-window.json](../scripts/measurement-window.json), which the comparisons with Ghostty and Command Prompt also use. `make test` fails if a layout change means that this size no longer holds 120 × 40.

Set `HAYATTY_PTY_LOG=1` before running `make measure-pty` to send the same synthetic logs through the `--log` pipe on either OS. The `core` stage still parses the input file directly. The `window` stage measures from the start signal through the paint that reflects completion. Unset the variable to compare the regular PTY with the same input, window size and history limit.

On macOS, `hidden` and `window` default to `HAYATTY_PTY_START=ready`. After launch, the trial waits for a visible key window, a waiting writer and two main-queue probes one display interval apart with no intervening paints. Set `HAYATTY_PTY_START=first` to start immediately after the first paint. Windows supports only `first`. Compare trials with the same start mode.

In `metrics`, `first_frame_ms`, `ui_ready_ms` (macOS only) and `start_ms` measure time from trial initialization to first paint, UI readiness and the start signal. In `first` mode the probes record readiness while output is flowing, without waiting for paints to stop. `first_handoff_ms` measures the delay from the first enqueue attempt to the first consumption. `queue_wait_ms` totals time blocked on queue space.

A `hidden` trial that paints during measurement goes into `excluded_samples` with reason `hidden_painted` and the paint count. It contributes no entry to `samples` and has no `mb_s` rate. The startup wait is limited to 10 seconds and the parent allows 240 seconds for the entire trial.

Set `HAYATTY_PTY_INPUT=ascii` and `HAYATTY_PTY_STAGE=window` to select one input and stage. The core and history stages share the desktop compression queue. Run `make measure-history` to compare inline and desktop compression over five rounds of 150 MB of ASCII, then verify retained lines against paced input. Compare `window` and `hidden` using `paints_per_s` and `mean_paint_ms` as well as throughput. Use samples with at most 8% other CPU load when available. Each round allows up to five attempts per mode.

The core stage feeds memory in 64 KiB chunks with history. The PTY stages include writer startup and exit. They discard data, hand it off, parse without history, retain history, run the UI with output repaints suppressed, or wait for the last paint. Rates use source bytes. `read_bytes` counts the actual stream. Read buckets have inclusive upper bounds. Peak queued bytes include the pending send. `feed_ms` includes synchronous compression (`terminal.inline_ms`). Row conversion timing samples roughly one in 128 rows. Reader and consumer CPU times can overlap.

`empty_drains` counts UI queue checks that consumed no new bytes. Of these, `empty_end` counts checks that handled exit and `empty_history` counts the remaining checks that updated history. Timer callbacks that skip the queue are excluded.

### Compare startup, input, redraws and idle load

On a quiet Windows x64 or Apple silicon desktop, run this command from the repository root. Setup, tests and CI never start measurements.

```bash
make measure-ui
```

A window opens with temporary settings and an empty Git repository. After it closes, two more open in turn for the video and the falling letters. Keep each window visible and leave it untouched until it closes. A worker echoes synthetic input, so the timings exclude shell and PTY latency. The report contains no screen or terminal contents.

Each run writes a new `spike/target/hayatty-ui-<timestamp>-<pid>.json`. Set `CARGO_TARGET_DIR` to change the output directory. Run several times before and after a change on the same machine at the same scaling and refresh rate. Compare cold and warm runs separately. The `head` field identifies the Git commit and excludes uncommitted changes.

Leave trials with `valid` set to `false` out of comparisons. The system delays the threads of a window that is not in front, which looks just like a slower version. Offscreen drawing does not count toward this check. `video` and `rain` have a `valid` and `reasons` of their own. The possible `reasons` are:

- `not_focused`: the window was not in front when the measurement started
- `focus_lost`: the window left the front at least once between the first paint and the end of the measurement
- `busy`: other processes used more than 8% of the CPU in one of the sections
- `incomplete`: the measurement gave up. The report has no timings, and the command fails

| Field | Interpretation |
|---|---|
| `process_to_first_paint_ms` | OS process creation to the end of the first paint that includes the synthetic prompt. `launch_to_first_paint_ms` starts when the parent requests launch. |
| `typing` | For 40 characters, `echo_ms` measures receipt to the paint containing the echo. The trial waits 35–65 ms after each echo paint before sending the next character. `paints_per_key` includes extra redraws. |
| `rapid_typing` | Repeats the 40-character trial with an 8–14 ms pause to check for delays when echoes arrive within one refresh interval on a 60 Hz display. |
| `output` | Paint rate and median and p99 paint duration (`draw_ms`) during 400 lines of output paced at roughly 4 ms per line. Each phase's `events` gives the paint count and total duration, coalesced UI notifications and Git launches. `producer_ms` is the time the synthetic shell took to send everything and `producer_sleep_ms` is the part it slept. If `producer_sleep_ms` grows as much as `seconds`, the shell was late and not the app. |
| `blink` | The cost of a blinking cursor: process CPU time, wakes, paints and Git launches over 10 seconds, starting 2 seconds after the last output. `events.blinks` counts how often the cursor appeared or disappeared without repainting the text. Git is the only child the app launches in this scenario. Windows counts returns from `GetMessageW` and `MsgWaitForMultipleObjectsEx`. macOS counts process interrupt wakeups. |
| `idle` | The same values over another 10 seconds, after a further 5-second pause that lets the cursor come to rest. If Windows is set to never stop the caret, these values include blinking. Check that `events.blinks` is 0. In `blink` and `idle`, `threads` splits the CPU time into the measuring thread (`measure_cpu_ms`) and the other threads of the app (`app_cpu_ms`). |
| `memory` | Memory read after `idle` has ended. macOS reports resident memory (`rss_bytes`), `phys_footprint_bytes` and the number of buffers behind the window (`drawables`). Windows reports the working set (`working_set_bytes`) and private bytes (`private_bytes`). |
| `offscreen` | Prompt, ASCII, colored text, gauges, Japanese, grouped and mixed text, command markers, a rainbow image (`rainbow`) and one frame of falling letters (`rain`) at 120 columns × 40 rows, 1120 × 710, 1920 × 1080 and 3840 × 2160. Each case reuses a 1× bitmap. After one warm-up, `draw_ms` gives the median and 99th percentile of 31 draws and `total_draw_ms` gives their sum. `rain` is drawn after `updates`, so that it cannot affect the other samples. |
| `updates` | Receives 31 scrolling lines and draws what changed into a bitmap at 1120 × 710 and 2510 × 1370. The scenes are a colored log (`log`), a tab shared over MCP (`shared`), a tab with a word left selected (`selection`), a running command that scrolls above eight fixed rows (`region`), an open search with a visible match (`search`), a pointer that crosses rows of links without output (`hover`) and synchronized output that rewrites every line to change one and arrives in two reads (`sync`) or in one (`rewrite`). `full_paints` counts repaints of the whole window and `rows_per_update` averages the rows drawn each time. `receive_ms` and `draw_ms` time the two steps. A single row changes in `rewrite`, so `rows_per_update` should be 1. On macOS it goes up when a glyph reaches into the next row. macOS also repaints the whole window whenever a line scrolls. |
| `operations` | Operates tabs, panes, the settings and the filter at 1120 × 710 and draws the results into a bitmap. See [below](#compare-operations) for the scenes and values. |
| `video` | A rainbow video at 30 frames per second for three seconds, with a different pair of colors in every cell, like tools that draw images and videos as text. It runs last, in a separate app with a 120 × 40 window, so that it cannot change the other values. `grid` gives the actual size. `cpu_percent` is CPU usage, where 100% is one core. `paints_per_s` is the paint rate and `draw_ms` is the duration of each paint. If `paints_per_s` falls well below 30, the app cannot keep up, so compare `draw_ms` instead. |
| `rain` | Green letters that fall from the top of the screen, at the same rate and for the same time as `video`, in another separate app. It draws all 46 halfwidth katakana letters, leaving out small letters and sound marks, and 18 digits and symbols in eight colors. After the first frame, it writes only the cells that changed, which is 10–30% of a 120 × 40 screen per frame. This shows the cost of letters outside ASCII that change color at every cell, and of small changes all over the screen. Read the values as for `video`. |

Each section measured on the screen, such as `typing`, `rapid_typing`, `output`, `blink` and `idle`, also has these values. They come from one reading before the section and one after it, because reading in between would add load and wakes. A value that the system does not provide is `null`, not 0.

- `other_cpu_percent`: CPU usage of the other processes, where 100% is every core
- `instructions` and `cycles`: instructions executed and CPU cycles spent by the process (macOS only). They compare the amount of work even when other load makes the times vary

To count the `drawables`, the trial runs `vmmap` once after `idle`. Each buffer takes about 11 MiB, and their number changes shortly after a paint. Check whether it explains a difference in memory. Set `HAYATTY_MEASURE_SETTLE` to `1` to wait up to 60 seconds until at most one buffer is left before reading the memory. `settle_seconds` records the wait. Unset the variable before other trials.

On macOS, run `HAYATTY_MEASURE_LOG=1 make measure-ui` to measure typing below a fixed log and full redraws by color count. The trial uses Menlo 13, 120 columns × 40 rows and no sidebar. It fills 39 rows with blank lines, plain text, 2–6 colors, or symbols mixed with emoji (`symbols` is `true`). After each screen is painted it waits 100 ms, then types 40 characters on the last row at the `rapid_typing` cadence. Results appear in `fixed_log`. Divide `paint_ms` by `paints` in `typing.events` to get the paint time per key. With 40 samples, p99 is the maximum of each trial.

Set `HAYATTY_MEASURE_STYLES` to `1` to add `offscreen` scenes to `make measure-ui`. Compare bold text, colored text on a background, six-color diffs (`diff-color`), diffs with Japanese and Latin text (`diff-japanese`), upper half blocks in 216 colors (`half-block`), Hangul (`hangul`), file names with decomposed and precomposed kana (`kana-decomposed` and `kana-composed`), a background extending to the right edge, tables with vertical rules, dense and sparse braille, horizontal rules on the live screen and in scrollback, rules with corners, a table with rules and text, heavy rules (`heavy`), double rules (`double`), a table that mixes heavy and light rules (`heavy-table`), Cyrillic text, overlined text, wavy underlines on the first eighth or the full length of each line of text, italics, bold italics and Japanese italics against `ascii` at the same size. The mode also adds screens close to everyday use, with different text in every row. Compare colored code with `│` after the line numbers (`code-rule`), two panes side by side (`split-rule`) and a table (`table-rule`) with the same screens drawn with `|` and `-` (`code-ascii`, `split-ascii` and `table-ascii`). Compare the output of a command selected by a click (`command-selected`) with the same output before the click (`command`). `listing` shows file details in ASCII followed by Japanese names. Each scene reports its first draw in `first_draw_ms` and the median of the next 31 draws in `draw_ms.p50`. The `cpu_ms` field includes process CPU time for offscreen setup and all 32 draws when available. Unset the variable after the trial.

Set `HAYATTY_MEASURE_HEADERS` to `1` and run `make measure-ui` to compare 19 idle background tabs (`idle`) with staggered updates to progress (`progress`) or titles (`title`) every 50 ms per tab. Git diff display is off. Each entry in `headers` records the requested window size (`requested_size`), actual drawing area (`size`), columns and rows (`grid`) and visible tab count (`visible_tabs`). The trial sends 40 keys to the foreground tab and waits for the row containing each echo to be painted. The increase in p99 over idle (`p99_delta_ms`) should stay within 2 ms. Compare full paints while typing (`events.full_paints`) and in the preceding half second (`without_input.full_paints`). Header changes alone should cause zero full paints. Unset the variable before other trials.

Set `HAYATTY_MEASURE_TERMINALS=1` and run `make measure-ui` to compare typing in a window with one terminal and with 20. Each terminal is a real session, through ConPTY on Windows and a PTY on macOS. The trial sends 200 keys to the foreground terminal and times each one from sending the key to painting the row that contains its echo. Meanwhile the 19 background terminals wait (`idle`), redraw a few rows 30 times a second (`agent`), print 300 lines a second (`log`) and print without a pause (`flood`). Only one terminal prints in the last two scenes. In `stream`, a background terminal prints 8 MB a second. In `status`, the foreground terminal itself updates another row 500 times a second in short writes. Check these values under `terminals`:

- `p99_delta_ms`: the increase in p99 over a single idle terminal, which should stay within 2 ms. This target excludes `flood`, where the child processes use up the CPU
- `threads`: the thread count of the process, which should not depend on the number of terminals. On macOS it includes dispatch workers, which come and go with the load, so compare `threads_without_workers` instead
- `cpu_percent` and `background_mb_per_s`: CPU usage of the app (100% per core) and the rate at which it processed background output

On Windows, the trial uses inbox ConPTY by default. Set `HAYATTY_CONPTY_DIR` to a folder with `conpty.dll` and `OpenConsole.exe` to measure the bundled version. Unset the variables afterwards.

On Windows, set `HAYATTY_MEASURE_DRAG=1` and run `make measure-ui` to select text with 250 mouse moves sent to the trial window over two seconds. Automatic copying is off. Add `HAYATTY_MEASURE_ROWS=1` to request 2510 × 1370. Verify the actual size and scale in `drag.window_px` and `drag.dpi`. Check `drag.ui_cpu_ms` for UI thread CPU time and `drag.full_paints` for full paints including the initial press. Keep the trial window in front and the pointer still. Unset both variables afterwards.

On Windows, set `HAYATTY_MEASURE_WHEEL=1` and run `make measure-ui` to scroll through 2,100 synthetic lines, 30 wheel steps up and 30 down. Each step must move three rows. Compare `step_ms` (from posting the message to completing the paint), `full_paints` and `rows` under `wheel.up` and `wheel.down`. The p99 of 30 steps is the slowest step. The trial then turns the wheel down another 125 steps, one every 8 ms, where nothing can move: first at the latest row (`wheel.latest`), then over a full-screen app that ignores the mouse (`wheel.alternate`). The window doesn't change, so `events.paints` (all paints) and `full_paints` (paints of the whole window) should both be zero. `process_cpu_percent` counts one core as 100%. Add `HAYATTY_MEASURE_ROWS=1` to request the larger window and verify the actual drawing area in `wheel.client_px`. Unset both variables afterwards.

On Windows, set `HAYATTY_MEASURE_COMMANDS=1` and run `make measure-ui` to send Enter seven times, waiting 1.2 seconds between synthetic commands. The shell alternates between success and failure. Check `commands.enter_to_paint_ms` for the time from sending Enter to drawing the next OSC 133 prompt and `commands.full_paints` for the total number of full paints. The individual times and exit codes are in `commands.samples`. Add `HAYATTY_MEASURE_ROWS=1` to request the larger window. Unset both variables afterwards.

Set `HAYATTY_MEASURE_ROWS` to `1` and run `make measure-ui` to compare 40 keystrokes that update the input row alone (`single`) with 40 that also update the bottom row (`pair`). The trial then streams 200 lines each of ASCII and Japanese at 16 ms intervals. Check `grid` for the actual column and row counts. The total in `events.paint_ms` excludes scrolling before paint. Process CPU usage in `cpu_percent` includes scrolling. Unset the variable before other trials.

Set `HAYATTY_MEASURE_SPLIT` to `1` and run `make measure-ui` to hide the cursor, send the echoed character 1 ms later and restore the cursor in separate messages. Both typing trials time the paint containing the character. During 256 MiB of continuous output, `typing_under_load` sends a key every 83 ms and reports paints per second, CPU usage (100% per core) and throughput in MB/s. Unset the variable before other trials.

Set `HAYATTY_MEASURE_ECHO_FRAMES` to `1` before `make measure-ui` to type 60 characters into an app that keeps rewriting another row every 33 ms, for each shape of the reply. Synchronized output arrives in one read (`complete`) or two (`split`), or a title update comes first (`title`). In `echo_frames`, `echo_ms` gives the times, `over_5_ms` counts replies slower than 5 ms and `max_delta_ms` is the difference from the maximum of `complete`. Remove the variable before other measurements.

Set `HAYATTY_MEASURE_ECHO_FRAMES` to `braille` to measure the same three replies while a 76-column, 22-row Braille graph updates every 33 ms below the input row. The peaks move five columns back and forth. The terminal needs at least 76 columns and 23 rows including the input row. The JSON field `background` identifies the graph as `braille` and the single-character update as `spinner`. For each reply in `echo_frames`, `frames` counts updates sent.

Set `HAYATTY_MEASURE_EMOJI` to `1` and run `make measure-ui` to print “✅ done” on a separate line every other keystroke. Check `typing.echo_ms` for input latency. Compare the `emoji` and `ascii` scenes in `offscreen` to measure the cost of an emoji at the start of each line. Unset the variable to resume normal measurements.

In this mode, `offscreen` measures ASCII in one to six colors. Each row contains 96 characters at 120 columns × 40 rows or 384 characters at 3840 × 2160. Multi-color rows change color every four characters.

The `mixed` scene combines timestamps, log levels, IDs, results and counts. The `grouped` scene puts the same ASCII characters first and the same Japanese characters last. Both fill 96 cells per row at 120 columns, so you can compare the cost of switching between character widths.

See [performance goals](adr/11-performance.md) for `budgets`. Paint handlers finish before presentation. The input budget is a difference from a minimal application, so `echo_ms` alone cannot establish a pass. Wake counts also use different definitions across platforms.

#### Compare operations

`operations` times single operations, apart from `updates`. Both systems operate the same scenes at the same size (1120 × 710 at 1×, 13-point text and a sidebar of 228). Clicks and drags go through the mouse handling of the window. The settings, typing into the filter and scrolling use the code behind the keys and the wheel. Every group starts with an app state of its own, so no tabs or panes are left from another one.

| Scene | Operation |
|---|---|
| `tab-create` | Click the add button next to a single tab |
| `tab-switch` | Select five tabs in turn, each with a screen full of output |
| `divider-right-drag`, `divider-down-drag` | Split right, then down, and drag the vertical divider by up to ±32 and the horizontal one by up to ±3 rows between the three panes. A tab in the background keeps printing |
| `divider-right-release`, `divider-down-release` | Release the divider where it started |
| `settings-open`, `settings-close` | Open and close the settings |
| `filter-open` | Open the filter on 1,000 lines of output and read all of them |
| `filter-search` | Type a word that only the last line has and finish the search |
| `filter-append` | Search 10 new lines that arrive while the word is still entered |
| `filter-scroll` | Turn the wheel by three rows with every line listed |
| `filter-copy` | Click the button that copies the output and build the text of every line. The clipboard stays untouched |
| `filter-paged-*` | Repeat the same five operations on 4,000 lines. Output beyond 256 KiB is read in pages instead of being copied |
| `split-right-hover`, `split-down-hover` | Move the pointer onto a split button, which previews the new pane |
| `split-right-output`, `split-down-output` | Receive a line of output during the preview |
| `split-leave` | Move the pointer back to the terminal |
| `split-right`, `split-down` | Click a split button |
| `tab-title-1`, `tab-title-2`, `tab-title-10` | Repaint the whole window with 1, 2 or 10 tabs, one of which has a long name with Japanese and an emoji |

`operation_ms` is the time to handle the operation, `draw_ms` the time to draw into the bitmap and `total_ms` the time from the start of the operation to the end of the drawing. `first` has the first trial and `repeated` the median (`p50`) and maximum (`max`) of the others. `trials` counts all of them, and `full_paints` those that painted the whole window.

Every operation is followed by a check of the number of tabs, the position of the divider, the matching lines and so on. If one of them is wrong, every scene of the group fails. It has the reason in `failed` instead of any times.

`total_ms` leaves out the wait between asking the system for a repaint and its start, and the time until the result is on the screen. It ends at a different point than times taken from a real window, so do not compare the two directly. Native menus and the tooltips of tabs are not covered. `operations` adds a few seconds to a trial.

### Alternate between two versions

To compare versions, alternate between them under the same conditions. If you measure one after the other, a change in temperature or other load affects only one of them.

```bash
make compare-builds ARGS="main HEAD"
```

`ARGS` takes the version to compare with and the version under test. Each is a commit, branch or tag, or an executable built with the `measure-ui` feature. Commits are built in temporary worktrees, and the measurements start after both builds. They exclude uncommitted changes, so pass an executable to measure those.

The order is A, B, B, A, then B, A, A, B, which gives four trials per version. A trial that has `valid` set to `false` or takes longer than 300 seconds stays in the report with its reasons and is repeated. Leave the machine alone until the command ends.

| Argument | Meaning |
|---|---|
| `--rounds <n>` | Groups of four trials. The default is 2 |
| `--retries <n>` | Times to repeat an invalid trial (0–5). The default is 2 |

For every metric, `spike/target/hayatty-compare-<timestamp>.json` has the median and range of each version, the median difference between neighboring trials and whether the ranges overlap. The command prints the main metrics and those whose ranges do not overlap. `only_in` lists the metrics that only one version has, which also reveals a scene that failed. The command fails if a trial is still invalid after its repetitions.

Ranges that do not overlap are not yet proof of a difference. With four trials each, the ranges of two identical versions are apart in about 3% of the cases. With hundreds of metrics, a few are apart by chance. Measure again with `--rounds 4` to check one of them.

### Inspect the recorder on Windows

```powershell
mise exec -- cargo run --locked --manifest-path spike/Cargo.toml -p hayatty-rec -- --help
```

This prints the command list without starting a recording. Recordings may contain private terminal output. Keep them out of Git.

### Check AppleScript

Run [the AppleScript check](../scripts/check-applescript.applescript) with `osascript scripts/check-applescript.applescript` from the repository root. It brings Hayatty to the front and compares the workspace IDs before and after `activate`. It then creates a workspace and a tab, activates Hayatty again, and checks the selection, navigation, working directory and command output. It reopens `/tmp` as `/private/tmp` and checks the ID returned by `open workspace` against the current selection. Append `tab` to the command when both single-window mode and first-tab folder matching are on, or `workspace` when either is off, to verify the expected behavior. The script leaves one or two test workspaces open.

### Microsoft Store MSIX

Use Windows 11 x64 and the Windows SDK. Run `make store-check` to pack and unpack a temporary test MSIX, verify the DLLs it needs, ConPTY and the terminal core, then discard the package. This step does not install the app or register a certificate.

Package icons come from `assets/icons/app_512.png`. To keep the taskbar from filling the background with a color, the script adds unplated versions (`altform-unplated`, and `altform-lightunplated` for the light theme) at sizes from 16 to 256 px and indexes them in `resources.pri` with MakePri from the Windows SDK. The check verifies that every unpacked image has transparent corners and the expected size and qualifiers. After an update, look at the taskbar icon both pinned and running, the Start menu and `Alt` + `Tab` in light and dark themes.

The check activates the unpacked Explorer extension and verifies its initial state. It creates and removes a shortcut in a temporary folder, checks that an edited or replaced shortcut is still shown and removed, and checks that a file with the same name but another target survives. With a signed package installed alongside the standalone edition, toggle both controls independently. Check that right-clicking a folder or its background opens the Store edition in a path containing spaces and Japanese characters. Repeat after restarting and after updating.

The unpacked manifest check also verifies `ja-jp` and `en-us`. Before submitting, restart to verify the saved language and the Explorer title, and verify that **Auto** selects English with only unsupported OS languages.

#### Listing text and images

[listings.toml](../packaging/store/listings.toml) holds the description, short description and feature list. When a feature changes, update both languages in the same change. A release copies the text to the Store.

Manage images, keywords, the price and the privacy policy URL in Partner Center. Retake the images after a visible UI change.

1. Select **日本語** and **English** in the submission build. Capture the main window, the emoji picker and the Theme and MCP settings at the same window size and scale. Use sample names and synthetic output. Check for personal paths, accounts, connection details and notifications. The README also uses the main window image. Save the other images outside the repository in a folder for each language.
2. Start an update in Partner Center and replace the images for each language. Check for clipped labels, replace the MSIX and submit. Turn `store` off when you run Release for this version.

#### Submitting from Release

After a production Release run publishes to GitHub Releases, its `store` job submits an update to the Store. The job copies the published submission and replaces only the MSIX, the listing text and **What's new in this version**, which links to that version on GitHub Releases. It ends once the submission reaches certification. With the current publishing option, the update goes live as soon as it passes. Turn `store` off for versions you do not want in the Store.

The job fails without submitting anything in these cases. GitHub Releases is not affected.

- **The previous submission is in certification.** Wait until it is published, then rerun the failed job.
- **There is a draft in Partner Center.** Submit or delete it, then rerun the job.
- **The app is not free, or it has anything other than a single x64 package.** Submit in Partner Center.
- **The same or a newer version is already published.** There is nothing to submit.

If the reply to a draft creation request never arrives, the job checks for a pending submission and links to Partner Center in the run summary. It leaves the draft alone because someone else may have created it. Check the submission ID and contents, delete only a draft you can identify as an unwanted result of this run, then rerun the failed job.

A submission at `CommitFailed` stays there so that you can find the cause. Look it up in Partner Center, delete the submission and rerun the job. If you edit a submission from the job in Partner Center, [the API can no longer commit it](https://learn.microsoft.com/en-us/windows/uwp/monetize/create-and-manage-submissions-using-windows-store-services).

The credentials are in the `Microsoft Store` GitHub environment, and only a Release run on main can use them. Run `make test-store-submit` to check the script against a local stand-in. It does not connect to the Store.

#### Building locally

For manual submission, open Hayatty’s product identity in Partner Center. Set the corresponding environment variables used by the [packaging script](../packaging/store/package.ps1) and run `make store` at the release commit. Use these three fields.

- Package name (`Package/Identity/Name`)
- Publisher (`Package/Identity/Publisher`, including the `CN=` prefix)
- Publisher display name (`Package/Properties/PublisherDisplayName`)

The unsigned MSIX under `dist/store/` is for Partner Center. A production Release run builds the same file from the GitHub Actions variables of the same names and saves it in the `store-msix` artifact. Dry runs and runs with all three variables absent only validate packaging. GitHub Releases continues to host the standalone installers and portable archives.

## App icons

The two source PNGs live in [assets/icons/](../assets/icons/). After replacing `app_128.png` and `app_512.png`, run `make icons` to regenerate [the README image](images/app.png), [app.ico](../assets/icons/app.ico) and [app.icns](../assets/icons/app.icns).

Windows embeds the icon in `hayatty.exe`. The Mac bundle includes `app.icns`.

The title bar uses a [transparent icon](../assets/icons/app_transparent.png). `make icons` turns this 512 × 512 PNG into `titlebar.ico` for Windows and `titlebar.png` for Mac.

`make icons` also renders the [status bar SVGs](../assets/icons/octicons/) from GitHub’s [Octicons](https://github.com/primer/octicons/tree/29e4a4b83fd280f6bb05ac903e5ea36aa80001b7/icons) (`repo` and `git-branch`). The app uses the rendered icons directly.

## How the core works

[hayatty-vt](../spike/crates/hayatty-vt/) implements its own VT parser, screen, scrollback and text extraction in Rust. It uses `unicode-width` for character widths and `lz4_flex` for compression.

The recorder uses `alacritty_terminal` by default to answer terminal queries. The test suite compares Hayatty with Alacritty and can optionally include libghostty-vt.

| Source | What to look for |
|---|---|
| [parser.rs](../spike/crates/hayatty-vt/src/parser.rs) | How incoming bytes become terminal operations |
| [term.rs](../spike/crates/hayatty-vt/src/term.rs) | How operations change the screen and how text is extracted |
| [history.rs](../spike/crates/hayatty-vt/src/history.rs) | How lines move into compressed scrollback |
| [wrap.rs](../spike/crates/hayatty-vt/src/wrap.rs) | Where lines break at a given width |

## Desktop plans

- Keep startup time, memory use, input latency and idle load below Ghostty's as the number of terminals and the length of scrollback grow.
- Support Japanese IMEs, font fallback, JIS keyboards and Windows code pages without manual setup.

Both platforms support pane splitting and notifications. See the [user guide](usage.md) for instructions and the [design decisions](adr/12-decisions.md) for implementation details in Japanese. The [roadmap](adr/13-roadmap.md) records the original plan.

## Further reading

- [Design index](adr/README.md) — requirements, architecture and open questions.
- [Prototype guide](../spike/README.md) — workspace layout, recording format and commands.
- [Core results](../spike/RESULTS.md) — parsing, memory use and resizing.
- [Windows results](../spike/RESULTS-pty.md) — ConPTY behavior and comparisons using recorded output.

These documents are in Japanese.

## Fonts and data sources

Hayatty uses the [MIT license](../LICENSE). The default UI font is Yu Gothic UI on Windows and the system font on macOS. The Windows terminal uses Cascadia Mono with Consolas as a fallback. It uses BIZ UDGothic or Yu Gothic for Japanese and Segoe UI Symbol for missing symbols. The Mac app includes Fira Code Regular and Bold and Symbols Nerd Font Mono. Installed fonts take precedence. A standalone executable outside the app bundle skips the bundled fonts. If Fira Code is unavailable, Hayatty uses Menlo.

The packager checks all three font files and places the [sources and licenses](../assets/fonts/NOTICES.txt) and [SHA-256 digests](../assets/fonts/SHA256SUMS) in `Contents/Resources/fonts` alongside them.

Hayatty renders emoji with Segoe UI Emoji on Windows and Apple Color Emoji on Mac. Search uses data from [Unicode CLDR](https://github.com/unicode-org/cldr-json), [Emojibase](https://github.com/milesj/emojibase), [emoji-ja](https://github.com/yagays/emoji-ja), [emojilib](https://github.com/muan/emojilib) and [Mozc](https://github.com/google/mozc). See [LICENSE](../LICENSE) for their terms.

GitHub distributes Octicons under the [MIT license](https://github.com/primer/octicons/blob/29e4a4b83fd280f6bb05ac903e5ea36aa80001b7/LICENSE). Run `hayatty --license` to read the copyright notices and license terms.
